/// Synchronous readers of Linux GPU telemetry in sysfs and procfs, to call on
/// a plugin-owned background isolate (`workers.dart`), never on the UI
/// isolate. Plain Dart, without Flutter.
library;

export 'src/services/linux_devfreq_gpu.dart'
    show
        DrmGpuBusyMeter,
        discoverGpuThermalZones,
        findGpuDevfreqDir,
        findMobileGpuBusyFile,
        parseGpuBusyContent;
