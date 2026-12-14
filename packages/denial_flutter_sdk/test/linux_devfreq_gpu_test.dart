import 'dart:io';

import 'package:denial_flutter_sdk/src/services/linux_devfreq_gpu.dart';
import 'package:denial_flutter_sdk/src/services/linux_gpu_usage.dart';
import 'package:test/test.dart';

/// A mainline Adreno as the Motorola Edge 70 shows it: a devfreq device with
/// no load file, a DRM client's fdinfo and two GPU thermal zones.
({Directory sys, Directory proc, File fdinfo}) _adrenoTree() {
  final root = Directory.systemTemp.createTempSync('denial-devfreq-gpu-');
  addTearDown(() => root.deleteSync(recursive: true));
  final sys = Directory('${root.path}/sys');
  final proc = Directory('${root.path}/proc');

  final devfreq = Directory('${sys.path}/class/devfreq/3d00000.gpu')
    ..createSync(recursive: true);
  File('${devfreq.path}/cur_freq').writeAsStringSync('259000000\n');
  Directory('${sys.path}/class/devfreq/1d84000.ufshc')
      .createSync(recursive: true);

  for (final (zone, type, temp) in [
    ('thermal_zone0', 'cpu0-thermal', '61000'),
    ('thermal_zone21', 'gpuss0-thermal', '24800'),
    ('thermal_zone22', 'gpuss1-thermal', '25600'),
  ]) {
    final dir = Directory('${sys.path}/class/thermal/$zone')
      ..createSync(recursive: true);
    File('${dir.path}/type').writeAsStringSync('$type\n');
    File('${dir.path}/temp').writeAsStringSync('$temp\n');
  }

  Directory('${proc.path}/4242/fd').createSync(recursive: true);
  Directory('${proc.path}/4242/fdinfo').createSync(recursive: true);
  Link('${proc.path}/4242/fd/15').createSync('/dev/dri/card0');
  final fdinfo = File('${proc.path}/4242/fdinfo/15')
    ..writeAsStringSync(_fdinfo(594739223));
  return (sys: sys, proc: proc, fdinfo: fdinfo);
}

String _fdinfo(int engineNs) =>
    '''
drm-driver:\tmsm
drm-client-id:\t507
drm-engine-gpu:\t$engineNs ns
drm-cycles-gpu:\t676365199
drm-maxfreq-gpu:\t1150000000 Hz
''';

void main() {
  test('parseGpuBusyContent handles sysfs percent, kgsl, and devfreq load', () {
    expect(parseGpuBusyContent('42\n'), closeTo(0.42, 1e-6));
    expect(parseGpuBusyContent('25000 100000\n'), closeTo(0.25, 1e-6));
    expect(parseGpuBusyContent('0 0\n'), 0.0);
    expect(parseGpuBusyContent('68@645000000\n'), closeTo(0.68, 1e-6));
    expect(parseGpuBusyContent('bad'), isNull);
  });

  test('parseDrmFdinfo reads client id and engine duration', () {
    final parsed = parseDrmFdinfo('pos:\t0\nflags:\t02000002\n${_fdinfo(125)}');
    expect(parsed, isNotNull);
    expect(parsed!.clientId, 507);
    expect(parsed.engineNs, 125);
    expect(parseDrmFdinfo('drm-driver:\tmsm\ndrm-client-id:\t1\n'), isNull);
  });

  test('finds the GPU among devfreq devices and its thermal zones', () {
    final tree = _adrenoTree();
    final devfreq = findGpuDevfreqDir(tree.sys.path);
    expect(devfreq, endsWith('/class/devfreq/3d00000.gpu'));
    expect(findMobileGpuBusyFile(tree.sys.path, devfreq), isNull);
    expect(
      discoverGpuThermalZones(tree.sys.path)
          .map((zone) => zone.parent.path.split('/').last),
      ['thermal_zone21', 'thermal_zone22'],
    );
  });

  test('samples busy time from fdinfo and the hottest GPU zone', () {
    final tree = _adrenoTree();
    var nowUs = 0;
    final sampler = DevfreqGpuSampler(
      sysRoot: tree.sys.path,
      procRoot: tree.proc.path,
      clockMicroseconds: () => nowUs,
    );

    final first = sampler.read();
    expect(first, isNotNull);
    expect(first!.usage, 0.0);
    expect(first.temperatureC, closeTo(25.6, 1e-6));

    // 2 s later the client has been busy for 0.5 s of it.
    nowUs += 2000000;
    tree.fdinfo.writeAsStringSync(_fdinfo(594739223 + 500000000));
    expect(sampler.read()!.usage, closeTo(0.25, 1e-6));
  });

  test('a devfreq load file is read directly', () {
    final tree = _adrenoTree();
    File('${tree.sys.path}/class/devfreq/3d00000.gpu/load')
        .writeAsStringSync('42@259000000\n');
    final sampler = DevfreqGpuSampler(
      sysRoot: tree.sys.path,
      procRoot: tree.proc.path,
    );
    expect(sampler.read()!.usage, closeTo(0.42, 1e-6));
  });

  test('a machine without a devfreq GPU reads nothing', () async {
    final root = Directory.systemTemp.createTempSync('denial-devfreq-none-');
    addTearDown(() => root.deleteSync(recursive: true));
    Directory('${root.path}/class/devfreq/1d84000.ufshc')
        .createSync(recursive: true);
    expect(DevfreqGpuSampler(sysRoot: root.path).read(), isNull);
    // The service's facade decides from sysfs alone, without the worker.
    expect(await DevfreqGpuReader(sysRoot: root.path).read(), isNull);
  });
}
