import 'dart:async';
import 'dart:io';

import 'package:denial_desktop/src/widgets/overview/recents_system_stats.dart';
import 'package:test/test.dart';

void main() {
  group('parsers', () {
    test('parseProcMeminfo reads MemTotal and MemAvailable', () {
      const content = '''
MemTotal:        8000000 kB
MemFree:         2000000 kB
MemAvailable:    3000000 kB
Buffers:          100000 kB
Cached:           900000 kB
''';
      final result = parseProcMeminfo(content);
      expect(result, isNotNull);
      expect(result!.totalBytes, 8000000 * 1024);
      expect(result.usedBytes, 5000000 * 1024);
    });

    test('parseProcMeminfo falls back to MemFree + Buffers + Cached', () {
      const content = '''
MemTotal:        4000000 kB
MemFree:         1000000 kB
Buffers:          250000 kB
Cached:           750000 kB
''';
      final result = parseProcMeminfo(content);
      expect(result, isNotNull);
      expect(result!.totalBytes, 4000000 * 1024);
      expect(result.usedBytes, 2000000 * 1024);
    });

    test('parseProcStatCores parses aggregate and sorted per-core ticks', () {
      const content = '''
cpu  100 10 40 800 50 0 0 0 0 0
cpu1 60 0 20 120 0 0 0 0
cpu0 40 10 20 680 50 0 0 0
intr 12345 0 0
''';
      final parsed = parseProcStatCores(content);
      expect(parsed.aggregate, isNotNull);
      expect(parsed.aggregate!.busy, 150);
      expect(parsed.aggregate!.total, 1000);
      expect(parsed.cores.map((c) => c.coreIndex).toList(), <int>[0, 1]);
      expect(parsed.cores[0].busy, 70);
      expect(parsed.cores[0].total, 800);
      expect(parsed.cores[1].busy, 80);
      expect(parsed.cores[1].total, 200);
    });

    test(
      'parseGpuBusyContent handles sysfs percent, kgsl, and devfreq load',
      () {
        expect(parseGpuBusyContent('42\n'), closeTo(0.42, 1e-6));
        expect(parseGpuBusyContent('25000 100000\n'), closeTo(0.25, 1e-6));
        expect(parseGpuBusyContent('0 0\n'), 0.0);
        expect(parseGpuBusyContent('68@645000000\n'), closeTo(0.68, 1e-6));
        expect(parseGpuBusyContent('bad'), isNull);
      },
    );

    test('parseDpmSclkFreq reads active and max clocks', () {
      const content = '''
0: 500Mhz
1: 1200Mhz *
2: 2400Mhz
''';
      final parsed = parseDpmSclkFreq(content);
      expect(parsed, isNotNull);
      expect(parsed!.curHz, 1200000000);
      expect(parsed.maxHz, 2400000000);
    });

    test('parseDrmFdinfo reads client id and engine duration', () {
      const content = '''
pos:	0
flags:	02000002
drm-driver:	msm
drm-client-id:	284
drm-engine-gpu:	125000000 ns
drm-cycles-gpu:	900000
''';
      final parsed = parseDrmFdinfo(content);
      expect(parsed, isNotNull);
      expect(parsed!.clientId, 284);
      expect(parsed.engineNs, 125000000);
    });

    test('parseTemperatureC handles millidegrees and battery decidegrees', () {
      expect(parseTemperatureC('42500\n'), closeTo(42.5, 1e-6));
      expect(
        parseTemperatureC('312\n', decidegrees: true),
        closeTo(31.2, 1e-6),
      );
      expect(
        parseTemperatureC('28500\n', decidegrees: true),
        closeTo(28.5, 1e-6),
      );
      expect(parseTemperatureC('999000'), isNull);
    });
  });

  group('RecentsStatsCollector', () {
    test('collects RAM, per-core CPU, mobile devfreq GPU + fdinfo, and temps', () {
      final root = Directory.systemTemp.createTempSync('denial-recents-stats-');
      addTearDown(() => root.deleteSync(recursive: true));

      final proc = Directory('${root.path}/proc')..createSync(recursive: true);
      final sys = Directory('${root.path}/sys')..createSync(recursive: true);

      // /proc/meminfo
      File('${proc.path}/meminfo').writeAsStringSync('''
MemTotal:        8000000 kB
MemAvailable:    2000000 kB
''');

      // /proc/stat (sample 1)
      File('${proc.path}/stat').writeAsStringSync('''
cpu  100 0 100 800 0 0 0 0
cpu0 50 0 50 400 0 0 0 0
cpu1 50 0 50 400 0 0 0 0
''');

      // /sys/class/devfreq/3d00000.gpu
      final gpuDf = Directory('${sys.path}/class/devfreq/3d00000.gpu')
        ..createSync(recursive: true);
      File('${gpuDf.path}/cur_freq').writeAsStringSync('645000000\n');
      File('${gpuDf.path}/max_freq').writeAsStringSync('1150000000\n');
      File('${gpuDf.path}/available_frequencies')
          .writeAsStringSync('259000000 645000000 1150000000\n');

      // /sys/class/drm/card0 (signals DRM presence for fdinfo fallback)
      Directory('${sys.path}/class/drm/card0/device')
          .createSync(recursive: true);

      // /proc/1234/fd/5 -> /dev/dri/renderD128 and fdinfo/5
      Directory('${proc.path}/1234/fd').createSync(recursive: true);
      Directory('${proc.path}/1234/fdinfo').createSync(recursive: true);
      Link('${proc.path}/1234/fd/5').createSync('/dev/dri/renderD128');
      File('${proc.path}/1234/fdinfo/5').writeAsStringSync('''
drm-client-id: 42
drm-engine-gpu: 1000000000 ns
''');

      // Thermal zones (cpu, gpu, trip ignored) and battery
      final tzCpu0 = Directory('${sys.path}/class/thermal/thermal_zone0')
        ..createSync(recursive: true);
      File('${tzCpu0.path}/type').writeAsStringSync('cpu0-thermal\n');
      File('${tzCpu0.path}/temp').writeAsStringSync('44000\n');

      final tzCpu1 = Directory('${sys.path}/class/thermal/thermal_zone1')
        ..createSync(recursive: true);
      File('${tzCpu1.path}/type').writeAsStringSync('cpuss1-thermal\n');
      File('${tzCpu1.path}/temp').writeAsStringSync('51500\n');

      final tzCpuTrip = Directory('${sys.path}/class/thermal/thermal_zone2')
        ..createSync(recursive: true);
      File('${tzCpuTrip.path}/type').writeAsStringSync('cpu-trip\n');
      File('${tzCpuTrip.path}/temp').writeAsStringSync('95000\n');

      final tzGpu = Directory('${sys.path}/class/thermal/thermal_zone3')
        ..createSync(recursive: true);
      File('${tzGpu.path}/type').writeAsStringSync('gpuss0-thermal\n');
      File('${tzGpu.path}/temp').writeAsStringSync('47000\n');

      final bat = Directory('${sys.path}/class/power_supply/battery')
        ..createSync(recursive: true);
      File('${bat.path}/type').writeAsStringSync('Battery\n');
      File('${bat.path}/temp').writeAsStringSync('305\n');

      var now = DateTime.fromMillisecondsSinceEpoch(1000000);
      final collector = RecentsStatsCollector(
        procRoot: proc.path,
        sysRoot: sys.path,
        clock: () => now,
      );

      // First sample anchors CPU and DRM fdinfo deltas, immediately reports
      // RAM, GPU freq, and temperatures.
      final first = collector.sample();
      expect(first.ramTotalBytes, 8000000 * 1024);
      expect(first.ramUsedBytes, 6000000 * 1024);
      expect(first.cpuCoreCount, 2);
      expect(first.cpuPerCoreUsage, isEmpty);
      expect(first.gpuUsage, isNull);
      expect(first.gpuFreqHz, 645000000);
      expect(first.gpuMaxFreqHz, 1150000000);
      expect(first.cpuTempC, closeTo(51.5, 1e-6));
      expect(first.gpuTempC, closeTo(47.0, 1e-6));
      expect(first.batteryTempC, closeTo(30.5, 1e-6));

      // Advance counters by 1 second: core0 75% busy, core1 25% busy, GPU 40%.
      now = now.add(const Duration(seconds: 1));
      File('${proc.path}/stat').writeAsStringSync('''
cpu  150 0 150 900 0 0 0 0
cpu0 100 0 75 425 0 0 0 0
cpu1 50 0 75 475 0 0 0 0
''');
      File('${proc.path}/1234/fdinfo/5').writeAsStringSync('''
drm-client-id: 42
drm-engine-gpu: 1400000000 ns
''');

      final second = collector.sample();
      expect(second.cpuTotalUsage, closeTo(0.5, 1e-6));
      expect(second.cpuPerCoreUsage.length, 2);
      expect(second.cpuPerCoreUsage[0], closeTo(0.75, 1e-6));
      expect(second.cpuPerCoreUsage[1], closeTo(0.25, 1e-6));
      expect(second.gpuUsage, closeTo(0.4, 1e-6));

      // Wire round-trip preserves all fields.
      final decoded = RecentsStatsSample.fromWire(second.toWire());
      expect(decoded.ramUsedBytes, second.ramUsedBytes);
      expect(decoded.cpuPerCoreUsage, second.cpuPerCoreUsage);
      expect(decoded.gpuUsage, second.gpuUsage);
      expect(decoded.gpuFreqHz, second.gpuFreqHz);
      expect(decoded.cpuTempC, second.cpuTempC);
      expect(decoded.gpuTempC, second.gpuTempC);
      expect(decoded.batteryTempC, second.batteryTempC);
    });
  });

  group('RecentsStatsSession', () {
    test(
      'does nothing until started and stops immediately on stop()',
      () async {
        var sampleCalls = 0;
        var stopCalls = 0;
        final emitted = <RecentsSystemStats>[];

        final session = RecentsStatsSession(
          pollInterval: const Duration(milliseconds: 60),
          warmUpDelay: const Duration(milliseconds: 20),
          sampleOverride: () async {
            sampleCalls++;
            return RecentsStatsSample(
              ramUsedBytes: 2 * 1024 * 1024 * 1024,
              ramTotalBytes: 8 * 1024 * 1024 * 1024,
              cpuTotalUsage: 0.25,
              cpuPerCoreUsage: const <double>[0.2, 0.3],
              cpuCoreCount: 2,
            );
          },
          onStopOverride: () => stopCalls++,
          onStats: emitted.add,
        );

        // Idle before start: nothing runs.
        await Future<void>.delayed(const Duration(milliseconds: 80));
        expect(sampleCalls, 0);
        expect(emitted, isEmpty);

        // Start: immediate sample + warm-up + periodic polls.
        session.start();
        await Future<void>.delayed(const Duration(milliseconds: 140));
        expect(sampleCalls, greaterThanOrEqualTo(3));
        expect(emitted.length, greaterThanOrEqualTo(3));

        // Stop: immediately halts all background work.
        session.stop();
        final countAtStop = sampleCalls;
        expect(stopCalls, 1);
        await Future<void>.delayed(const Duration(milliseconds: 140));
        expect(sampleCalls, countAtStop);

        session.dispose();
      },
    );

    test('real BackgroundWorker isolate collects live Linux stats and closes cleanly', () async {
      final firstSample = Completer<RecentsSystemStats>();
      final secondSample = Completer<RecentsSystemStats>();
      var count = 0;

      final session = RecentsStatsSession(
        pollInterval: const Duration(milliseconds: 250),
        warmUpDelay: const Duration(milliseconds: 80),
        onStats: (stats) {
          count++;
          if (count == 1 && !firstSample.isCompleted) {
            firstSample.complete(stats);
          } else if (count >= 2 && !secondSample.isCompleted) {
            secondSample.complete(stats);
          }
        },
      );

      session.start();
      final first = await firstSample.future.timeout(
        const Duration(seconds: 5),
      );
      expect(first.hasSample, isTrue);
      expect(first.ramTotalBytes, greaterThan(0));
      expect(first.cpuCoreCount, greaterThan(0));

      final second = await secondSample.future.timeout(
        const Duration(seconds: 5),
      );
      expect(second.cpuPerCoreUsage.length, second.cpuCoreCount);
      expect(second.cpuTotalUsage, isNotNull);

      session.stop();
      expect(session.running, isFalse);
      session.dispose();
    });

    test('caps rolling history at RecentsSystemStats.historyCapacity', () {
      var stats = RecentsSystemStats.empty;
      for (var i = 0; i < RecentsSystemStats.historyCapacity + 10; i++) {
        stats = stats.append(
          RecentsStatsSample(
            ramUsedBytes: i * 1024,
            ramTotalBytes: 100 * 1024,
            gpuUsage: 0.5,
            gpuFreqHz: 500000000,
            gpuMaxFreqHz: 1000000000,
            cpuTempC: 40.0 + i,
            gpuTempC: 35.0 + i,
          ),
        );
      }
      expect(stats.ramHistory.length, RecentsSystemStats.historyCapacity);
      expect(stats.gpuUsageHistory.length, RecentsSystemStats.historyCapacity);
      expect(stats.gpuFreqHistory.length, RecentsSystemStats.historyCapacity);
      expect(stats.cpuTempHistory.length, RecentsSystemStats.historyCapacity);
      expect(stats.gpuTempHistory.length, RecentsSystemStats.historyCapacity);
    });
  });
}
