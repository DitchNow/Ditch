import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math';

const runtimeDeploymentEnvironment = String.fromEnvironment(
  'DITCH_DEPLOYMENT_ENVIRONMENT',
  defaultValue: 'production',
);

class RuntimeTransport {
  RuntimeTransport({
    String? socketPath,
    this.terminalTimeout = const Duration(seconds: 8),
    String deploymentEnvironment = runtimeDeploymentEnvironment,
  }) : socketPath =
           socketPath ??
           defaultSocketPath(deploymentEnvironment: deploymentEnvironment);

  final String socketPath;
  final Duration terminalTimeout;
  String? _eventEpoch;
  int _eventSequence = 0;
  final _random = Random.secure();

  static String defaultSocketPath({
    String deploymentEnvironment = runtimeDeploymentEnvironment,
  }) {
    final home = Platform.environment['HOME'] ?? '.';
    final directory = switch (deploymentEnvironment) {
      'production' => 'The Ditch',
      'staging' => 'The Ditch Staging',
      _ => throw ArgumentError.value(
        deploymentEnvironment,
        'deploymentEnvironment',
      ),
    };
    return '$home/Library/Application Support/$directory/ditchd.sock';
  }

  Future<Map<String, dynamic>> request(Object body) async {
    final terminalRequest =
        body is Map &&
        body.keys.any((key) => key.toString().contains('ProjectTerminal'));
    final timeout = terminalRequest ? terminalTimeout : responseTimeout(body);
    final elapsed = Stopwatch()..start();
    Duration remaining() {
      final left = timeout - elapsed.elapsed;
      if (left <= Duration.zero) {
        throw TimeoutException('Runtime request deadline expired');
      }
      return left;
    }

    final socket = await Socket.connect(
      InternetAddress(socketPath, type: InternetAddressType.unix),
      0,
      timeout: timeout < const Duration(seconds: 2)
          ? timeout
          : const Duration(seconds: 2),
    );
    final id = _newRequestUuid();
    try {
      remaining();
      socket.writeln(
        jsonEncode({
          'protocol_version': 1,
          'id': id,
          'sent_at': DateTime.now().toUtc().toIso8601String(),
          'body': body,
        }),
      );
      await socket.flush().timeout(remaining());
      final line = await utf8.decoder
          .bind(socket)
          .transform(const LineSplitter())
          .first
          .timeout(remaining());
      if (terminalRequest) {
        final envelope = jsonDecode(line);
        if (envelope is! Map ||
            envelope['id'] != id ||
            envelope['protocol_version'] != 1) {
          throw const DitchRuntimeException(
            'terminal_response_mismatch',
            'Terminal response correlation failed.',
          );
        }
      }
      return parseRuntimeResponseLine(line);
    } finally {
      socket.destroy();
    }
  }

  // GitHub reads have a runtime deadline of ten minutes, plus bounded cleanup.
  // Keep the socket alive for batches instead of reporting failure before commit.
  static Duration responseTimeout(Object body) {
    if (body is Map && body['Peer'] is Map) {
      final peer = body['Peer'] as Map;
      final mutate = peer['Mutate'];
      final mutation = mutate is Map ? mutate['mutation'] : null;
      final setup = mutation is Map ? mutation['ProjectSetup'] : null;
      if (setup is Map &&
          {'install_codex', 'install_git'}.contains(setup['action'])) {
        return const Duration(seconds: 190);
      }
    }
    if (body is Map && body.containsKey('InstallRemoteRuntime')) {
      return const Duration(minutes: 5);
    }

    if (body is Map && body['GitHub'] is Map) {
      return const Duration(minutes: 12);
    }
    if (body is Map &&
        body.keys.any((key) => key.toString().contains('ProjectTerminal'))) {
      return const Duration(seconds: 8);
    }
    return const Duration(seconds: 100);
  }

  Future<Stream<Map<String, dynamic>>> subscribeEvents({
    int sinceSequence = 0,
  }) async => _readEvents(sinceSequence);

  Stream<Map<String, dynamic>> subscribeToolEvents() =>
      _readEvents(0, body: const {'ToolIntegration': 'Subscribe'});

  Stream<Map<String, dynamic>> _readEvents(
    int sinceSequence, {
    Object? body,
  }) async* {
    Socket? socket;
    try {
      // Open lazily so cancelling before listening cannot orphan a socket.
      socket = await Socket.connect(
        InternetAddress(socketPath, type: InternetAddressType.unix),
        0,
        timeout: const Duration(seconds: 2),
      );
      socket.writeln(
        jsonEncode({
          'protocol_version': 1,
          'id': _newRequestUuid(),
          'sent_at': DateTime.now().toUtc().toIso8601String(),
          'body':
              body ??
              (_eventEpoch == null
                  ? {
                      'SubscribeEvents': {'since_sequence': sinceSequence},
                    }
                  : {
                      'SubscribeEventsSince': {
                        'epoch': _eventEpoch,
                        'sequence': _eventSequence,
                      },
                    }),
        }),
      );
      await socket.flush();
      var firstEvent = true;
      final lines = utf8.decoder.bind(socket).transform(const LineSplitter());
      await for (final line
          in body == null
              ? lines.timeout(const Duration(seconds: 25))
              : lines) {
        // A denied subscription is a protocol error, not an ordinary event.
        final event = parseRuntimeResponseLine(line);
        if (body == null &&
            event['epoch'] is String &&
            event['sequence'] is num) {
          final epoch = event['epoch'] as String;
          final sequence = (event['sequence'] as num).toInt();
          final payload = event['event'];
          final snapshot =
              payload is Map && payload.containsKey('SnapshotReplaced');
          if (payload == 'Heartbeat') {
            firstEvent = false;
            yield event;
            continue;
          }
          // A live SnapshotReplaced is an ordinary sequenced event. Only the
          // subscription's replacement baseline means replay was unavailable.
          // Older runtimes omit the marker; be conservative once at attach.
          final reset =
              snapshot &&
              (event['subscription_reset'] == true ||
                  (!event.containsKey('subscription_reset') && firstEvent));
          firstEvent = false;
          if (!reset && _eventEpoch != null) {
            if (epoch == _eventEpoch && sequence <= _eventSequence) continue;
            if (epoch != _eventEpoch || sequence != _eventSequence + 1) {
              // Keep the last accepted cursor so reconnect can replay the gap.
              throw const DitchRuntimeException(
                'runtime_event_discontinuity',
                'Runtime events need replay. Reconnecting.',
              );
            }
          }
          if (reset && _eventEpoch != null) {
            event['terminal_output_gap'] = true;
          }
          _eventEpoch = epoch;
          _eventSequence = sequence;
        }
        yield event;
      }
    } finally {
      socket?.destroy();
    }
  }

  String _newRequestUuid() {
    final bytes = List<int>.generate(16, (_) => _random.nextInt(256));
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    final hex = bytes
        .map((byte) => byte.toRadixString(16).padLeft(2, '0'))
        .join();
    return '${hex.substring(0, 8)}-${hex.substring(8, 12)}-${hex.substring(12, 16)}-${hex.substring(16, 20)}-${hex.substring(20)}';
  }
}

class DitchRuntimeException implements Exception {
  const DitchRuntimeException(this.code, this.message);

  final String code;
  final String message;

  @override
  String toString() => '$code: $message';
}

Map<String, dynamic> parseRuntimeResponseLine(String line) {
  final decoded = jsonDecode(line);
  if (decoded is! Map<String, dynamic>) {
    throw const FormatException('runtime response was not an object');
  }

  final responseBody = decoded['body'];
  if (responseBody == 'Accepted') {
    return const {'Accepted': true};
  }
  if (responseBody is! Map<String, dynamic>) {
    throw const FormatException('runtime response body was not an object');
  }

  final error = responseBody['Error'];
  if (error is Map<String, dynamic>) {
    final code = error['code']?.toString() ?? 'runtime_error';
    final message = error['message']?.toString() ?? 'Unknown runtime error';
    throw DitchRuntimeException(code, message);
  }
  return responseBody;
}
