import 'dart:async';
import 'dart:io';
import 'dart:isolate';

import 'package:denial_flutter_sdk/src/services/background_worker.dart';
import 'package:denial_flutter_sdk/src/services/linux_gpu_usage.dart';
import 'package:denial_flutter_sdk/src/services/shell_worker.dart';
import 'package:test/test.dart';

final class _WorkerProbe {
  _WorkerProbe() {
    _eventsPort.listen((message) {
      if (message case ['started']) {
        startCount++;
      } else if (message case ['request', Object? value]) {
        requests.add(value);
        _completeRequestWaiters();
      } else if (message case ['gate', SendPort gate]) {
        if (_gateWaiters.isNotEmpty) {
          _gateWaiters.removeAt(0).complete(gate);
        } else {
          _pendingGates.add(gate);
        }
      }
    });
    _exitedPort.listen((_) {
      exitCount++;
      if (!_exited.isCompleted) {
        _exited.complete();
      }
    });
  }

  final ReceivePort _eventsPort = ReceivePort();
  final ReceivePort _exitedPort = ReceivePort();
  final Completer<void> _exited = Completer<void>();
  final List<SendPort> _pendingGates = <SendPort>[];
  final List<Completer<SendPort>> _gateWaiters = <Completer<SendPort>>[];
  final List<({int count, Completer<void> completer})> _requestWaiters =
      <({int count, Completer<void> completer})>[];

  int startCount = 0;
  int exitCount = 0;
  final List<Object?> requests = <Object?>[];

  SendPort get events => _eventsPort.sendPort;
  SendPort get exited => _exitedPort.sendPort;
  Future<void> get onExit => _exited.future;

  Future<SendPort> nextGate() {
    if (_pendingGates.isNotEmpty) {
      return Future<SendPort>.value(_pendingGates.removeAt(0));
    }
    final completer = Completer<SendPort>();
    _gateWaiters.add(completer);
    return completer.future;
  }

  Future<void> waitForRequests(int count) {
    if (requests.length >= count) {
      return Future<void>.value();
    }
    final completer = Completer<void>();
    _requestWaiters.add((count: count, completer: completer));
    return completer.future;
  }

  void _completeRequestWaiters() {
    _requestWaiters.removeWhere((waiter) {
      if (requests.length >= waiter.count) {
        if (!waiter.completer.isCompleted) {
          waiter.completer.complete();
        }
        return true;
      }
      return false;
    });
  }

  void close() {
    _eventsPort.close();
    _exitedPort.close();
  }
}

const Object _throwSentinel = '__throw__';

BackgroundWorkerEntrypoint _scriptedWorker({
  required SendPort events,
  required SendPort exited,
  required List<Object?> responses,
}) {
  return (List<SendPort> bootstrap) {
    Isolate.current.addOnExitListener(exited);
    events.send(const <Object?>['started']);
    var index = 0;
    serveBackgroundWorker(bootstrap, (operation, _) {
      events.send(<Object?>['request', operation]);
      final response = index < responses.length ? responses[index++] : null;
      if (response == _throwSentinel) {
        throw StateError('transient worker failure');
      }
      return response;
    });
  };
}

BackgroundWorkerEntrypoint _gatedSecondCallWorker({
  required SendPort events,
  required SendPort exited,
  Object? secondResponse,
  bool secondThrows = false,
}) {
  return (List<SendPort> bootstrap) {
    Isolate.current.addOnExitListener(exited);
    events.send(const <Object?>['started']);
    var callCount = 0;
    serveBackgroundWorker(bootstrap, (operation, _) async {
      callCount++;
      events.send(<Object?>['request', callCount]);
      if (callCount == 1) {
        return null;
      }
      final gate = ReceivePort();
      events.send(<Object?>['gate', gate.sendPort]);
      await gate.first;
      gate.close();
      if (secondThrows) {
        throw StateError('second call failed');
      }
      return secondResponse;
    });
  };
}

void main() {
  _WorkerProbe createProbe() {
    final probe = _WorkerProbe();
    addTearDown(probe.close);
    return probe;
  }

  BackgroundWorker createWorker(
    BackgroundWorkerEntrypoint entrypoint,
    String debugName,
  ) {
    final worker = BackgroundWorker(
      entrypoint: entrypoint,
      debugName: debugName,
    );
    addTearDown(worker.close);
    return worker;
  }

  test(
    'readNvidiaGpuSamples closes isolate on null and does not respawn',
    () async {
      final probe = createProbe();
      final nvidia = createWorker(
        _scriptedWorker(
          events: probe.events,
          exited: probe.exited,
          responses: const <Object?>[null],
        ),
        'test-nvidia-null',
      );
      final shellWorker = ShellWorker.forTesting(nvidia: nvidia);

      expect(await shellWorker.readNvidiaGpuSamples(), isNull);
      await probe.onExit.timeout(const Duration(seconds: 2));
      await probe.waitForRequests(1).timeout(const Duration(seconds: 2));
      expect(probe.startCount, 1);
      expect(probe.exitCount, 1);
      expect(probe.requests, <Object?>[1]);

      // Subsequent calls return null immediately without respawning.
      expect(await shellWorker.readNvidiaGpuSamples(), isNull);
      expect(await shellWorker.readNvidiaGpuSamples(), isNull);
      await Future<void>.delayed(const Duration(milliseconds: 50));
      expect(probe.startCount, 1);
      expect(probe.requests, <Object?>[1]);
    },
  );

  test('readNvidiaGpuSamples drains concurrent in-flight calls before closing', () async {
    final probe = createProbe();
    final nvidia = createWorker(
      _gatedSecondCallWorker(
        events: probe.events,
        exited: probe.exited,
        secondResponse: const <Object?>[
          <Object?>[0, 0.5, 62.0],
        ],
      ),
      'test-nvidia-concurrent',
    );
    final shellWorker = ShellWorker.forTesting(nvidia: nvidia);

    final first = shellWorker.readNvidiaGpuSamples();
    final second = shellWorker.readNvidiaGpuSamples();

    expect(await first, isNull);

    // The second call is still running in the worker, so the isolate stays up.
    final releaseSecond = await probe.nextGate().timeout(
      const Duration(seconds: 2),
    );
    expect(probe.exitCount, 0);

    // Once latched, new calls return null immediately without queueing behind
    // the still-blocked second request.
    final third = await shellWorker.readNvidiaGpuSamples().timeout(
      const Duration(seconds: 1),
    );
    expect(third, isNull);
    expect(probe.requests, <Object?>[1, 2]);

    releaseSecond.send(null);
    final secondSamples = await second.timeout(const Duration(seconds: 2));
    expect(secondSamples, hasLength(1));
    expect(secondSamples!.single.index, 0);
    expect(secondSamples.single.usage, 0.5);
    expect(secondSamples.single.temperatureC, 62.0);

    // Once the last in-flight request drains, the isolate closes promptly.
    await probe.onExit.timeout(const Duration(seconds: 2));
    expect(probe.startCount, 1);
    expect(probe.exitCount, 1);

    expect(await shellWorker.readNvidiaGpuSamples(), isNull);
    await Future<void>.delayed(const Duration(milliseconds: 50));
    expect(probe.startCount, 1);
    expect(probe.requests, <Object?>[1, 2]);
  });

  test(
    'readNvidiaGpuSamples stays alive on valid samples and empty sample lists',
    () async {
      final probe = createProbe();
      final nvidia = createWorker(
        _scriptedWorker(
          events: probe.events,
          exited: probe.exited,
          responses: const <Object?>[
            <Object?>[
              <Object?>[0, 0.42, 65.0],
            ],
            <Object?>[],
            <Object?>[
              <Object?>[0, 0.75, null],
            ],
          ],
        ),
        'test-nvidia-live',
      );
      final shellWorker = ShellWorker.forTesting(nvidia: nvidia);

      final first = await shellWorker.readNvidiaGpuSamples();
      expect(first, hasLength(1));
      expect(first!.single.usage, 0.42);
      expect(first.single.temperatureC, 65.0);

      // Transient utilization read failures return an empty list, not null.
      final empty = await shellWorker.readNvidiaGpuSamples();
      expect(empty, isNotNull);
      expect(empty, isEmpty);
      expect(probe.exitCount, 0);

      final third = await shellWorker.readNvidiaGpuSamples();
      expect(third, hasLength(1));
      expect(third!.single.usage, 0.75);
      expect(third.single.temperatureC, isNull);
      await probe.waitForRequests(3).timeout(const Duration(seconds: 2));
      expect(probe.startCount, 1);
      expect(probe.exitCount, 0);
    },
  );

  test('readDevfreqGpu latches null, drains concurrent calls, and stays independent from NVIDIA lane', () async {
    final nvidiaProbe = createProbe();
    final devfreqProbe = createProbe();

    final nvidia = createWorker(
      _scriptedWorker(
        events: nvidiaProbe.events,
        exited: nvidiaProbe.exited,
        responses: const <Object?>[
          <Object?>[
            <Object?>[0, 0.3, 55.0],
          ],
          <Object?>[
            <Object?>[0, 0.4, 56.0],
          ],
        ],
      ),
      'test-nvidia-independent',
    );
    final devfreq = createWorker(
      _gatedSecondCallWorker(
        events: devfreqProbe.events,
        exited: devfreqProbe.exited,
        secondResponse: const <Object?>[0.25, 41.0],
      ),
      'test-devfreq-concurrent',
    );
    final shellWorker = ShellWorker.forTesting(
      nvidia: nvidia,
      devfreqGpu: devfreq,
    );

    final firstNvidia = await shellWorker.readNvidiaGpuSamples();
    expect(firstNvidia, hasLength(1));

    final firstDevfreq = shellWorker.readDevfreqGpu();
    final secondDevfreq = shellWorker.readDevfreqGpu();

    expect(await firstDevfreq, isNull);
    final releaseSecond = await devfreqProbe.nextGate().timeout(
      const Duration(seconds: 2),
    );
    expect(devfreqProbe.exitCount, 0);

    // Latched call returns null immediately without waiting for secondDevfreq.
    expect(
      await shellWorker.readDevfreqGpu().timeout(const Duration(seconds: 1)),
      isNull,
    );

    releaseSecond.send(null);
    final reading = await secondDevfreq.timeout(const Duration(seconds: 2));
    expect(reading, isNotNull);
    expect(reading!.usage, 0.25);
    expect(reading.temperatureC, 41.0);

    await devfreqProbe.onExit.timeout(const Duration(seconds: 2));
    expect(devfreqProbe.startCount, 1);
    expect(devfreqProbe.exitCount, 1);

    expect(await shellWorker.readDevfreqGpu(), isNull);
    await Future<void>.delayed(const Duration(milliseconds: 50));
    expect(devfreqProbe.startCount, 1);

    // NVIDIA lane remains open and unaffected by devfreq latching.
    final secondNvidia = await shellWorker.readNvidiaGpuSamples();
    expect(secondNvidia, hasLength(1));
    expect(secondNvidia!.single.usage, 0.4);
    await nvidiaProbe.waitForRequests(2).timeout(const Duration(seconds: 2));
    expect(nvidiaProbe.startCount, 1);
    expect(nvidiaProbe.exitCount, 0);
  });

  test('transient errors do not latch unavailability, while errors after latch still close on drain', () async {
    final retryProbe = createProbe();
    final retryWorker = createWorker(
      _scriptedWorker(
        events: retryProbe.events,
        exited: retryProbe.exited,
        responses: const <Object?>[
          _throwSentinel,
          <Object?>[0.6, 48.0],
        ],
      ),
      'test-devfreq-retry',
    );
    final retryShellWorker = ShellWorker.forTesting(devfreqGpu: retryWorker);

    await expectLater(
      retryShellWorker.readDevfreqGpu(),
      throwsA(isA<BackgroundWorkerException>()),
    );
    expect(retryProbe.exitCount, 0);
    final recovered = await retryShellWorker.readDevfreqGpu();
    expect(recovered, isNotNull);
    expect(recovered!.usage, 0.6);
    await retryProbe.waitForRequests(2).timeout(const Duration(seconds: 2));
    expect(retryProbe.startCount, 1);

    // If an earlier concurrent call latched null and the trailing call throws,
    // the isolate must still be closed when in-flight drains to zero.
    final drainProbe = createProbe();
    final drainWorker = createWorker(
      _gatedSecondCallWorker(
        events: drainProbe.events,
        exited: drainProbe.exited,
        secondThrows: true,
      ),
      'test-nvidia-error-drain',
    );
    final drainShellWorker = ShellWorker.forTesting(nvidia: drainWorker);

    final first = drainShellWorker.readNvidiaGpuSamples();
    final second = drainShellWorker.readNvidiaGpuSamples();

    expect(await first, isNull);
    final releaseSecond = await drainProbe.nextGate().timeout(
      const Duration(seconds: 2),
    );
    releaseSecond.send(null);

    await expectLater(second, throwsA(isA<BackgroundWorkerException>()));
    await drainProbe.onExit.timeout(const Duration(seconds: 2));
    expect(drainProbe.exitCount, 1);
    expect(await drainShellWorker.readNvidiaGpuSamples(), isNull);
    await Future<void>.delayed(const Duration(milliseconds: 50));
    expect(drainProbe.startCount, 1);
  });

  test('GpuUsageService probes NVML once without DRM runtime PM entries and reclaims the worker on null', () async {
    final root = Directory.systemTemp.createTempSync('denial-gpu-service-');
    addTearDown(() => root.deleteSync(recursive: true));

    final probe = createProbe();
    final nvidia = createWorker(
      _scriptedWorker(
        events: probe.events,
        exited: probe.exited,
        responses: const <Object?>[null],
      ),
      'test-gpu-service-nvml',
    );
    final shellWorker = ShellWorker.forTesting(nvidia: nvidia);
    final service = GpuUsageService(
      drmRoot: root.path,
      nvml: NvmlReader(worker: shellWorker),
      devfreq: DevfreqGpuReader(worker: shellWorker, sysRoot: root.path),
    );

    expect(await service.read(), isEmpty);
    await probe.onExit.timeout(const Duration(seconds: 2));
    await probe.waitForRequests(1).timeout(const Duration(seconds: 2));
    expect(probe.startCount, 1);
    expect(probe.exitCount, 1);

    expect(await service.read(), isEmpty);
    await Future<void>.delayed(const Duration(milliseconds: 50));
    expect(probe.startCount, 1);
  });
}
