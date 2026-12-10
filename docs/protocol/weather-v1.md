# Denial weather D-Bus contract (`org.denialwm.Weather1`)

Denial reads lock-screen and widget weather from any user-session D-Bus service owning `org.denialwm.Weather`. The Dart shell never talks to the network or directly to weather providers: `deniald` watches the session bus, validates readings, and forwards snapshots to Flutter on `denial/weather_state`.

## Bus identity

- **Bus:** session bus
- **Service name:** `org.denialwm.Weather`
- **Object path:** `/org/denialwm/Weather`
- **Interface:** `org.denialwm.Weather1`

## Properties

All properties are read-only and emit `org.freedesktop.DBus.Properties.PropertiesChanged` when updated:

| Property | Type | Meaning |
| --- | --- | --- |
| `Available` | `b` | `true` when the provider holds a valid reading. |
| `TemperatureC` | `d` | Current temperature in degrees Celsius (`NaN` when unavailable). Formatting (`°C` vs `°F`) is done by the shell from `localization.temperatureUnit`. |
| `Condition` | `s` | One of `"clear"`, `"partly-cloudy"`, `"cloudy"`, `"fog"`, `"drizzle"`, `"rain"`, `"snow"`, `"storm"`, or `"unknown"`. Unrecognized values map to `"unknown"`. |
| `IsDay` | `b` | `true` during daytime, `false` at night. |
| `Location` | `s` | Short human-readable place label (clamped to 64 UTF-8 bytes; may be empty). |
| `UpdatedAt` | `x` | Unix timestamp in seconds when the reading was fetched (`0` if unavailable). Readings older than 6 hours are ignored. |
| `ProviderName` | `s` | Optional provider label (for example `"Open-Meteo"`), displayed in Settings. |

## Methods

- `Configure(a{sv})` -> `()` *(optional)*:
  `deniald` calls this whenever a provider appears on the bus or the user updates weather settings. Keys:
  - `"mode"` (`s`): `"off"`, `"auto"`, or `"manual"`
  - `"country"` (`s`): ISO 3166-1 alpha-2 country code (e.g. `"IT"`)
  - `"city"` (`s`): city name (e.g. `"Rome"`)
  Custom providers that manage their own location may ignore `Configure` or omit the method.
- `Refresh()` -> `()` *(optional)*:
  Advisory hint to refresh if stale.

## Activation and disabling

- Weather defaults to `mode = "off"`. While off (or in `manual` mode without both country and city), `deniald` does not activate `org.denialwm.Weather` and publishes an unavailable snapshot so clocks show `-`.
- To replace the default provider (`weatherd` from Phonewave), either drop a D-Bus activation file in `~/.local/share/dbus-1/services/org.denialwm.Weather.service` or mask `weatherd.service` and run any process owning `org.denialwm.Weather`.
