# Hardware wake gestures

A touch controller's double tap reaches Denial as KEY_WAKEUP (143) through
libinput, from any input device. It needs no configuration: a kernel driver
that reports its wake gesture as KEY_WAKEUP is enough.

KEY_WAKEUP lights the built-in panel (the first `DSI-`, `eDP-` or `LVDS-`
output) through the existing lock-frame and KMS policy, or replaces a
fingerprint-only ambient scene with ordinary locked UI. It also counts as a
key press, so every other dark display wakes as it would for any key. Beside
a desk, where other keys leave the phone's panel dark, KEY_WAKEUP still
lights it. An awake panel stays awake. The key never reaches a client and
never grants authentication.

## Turning the double tap off

`power.doubleTapToWake` in the settings turns waking by double tap off, and
Settings shows its switch where Denial can tell the double tap from any other
KEY_WAKEUP. Whoever builds the system for a phone says which input device
reports it, in `/etc/denial/wake-gestures.json`:

```json
{
  "double_tap": "synaptics_tcm_gesture"
}
```

- `double_tap`: the input device's name, as in `/proc/bus/input/devices`.

Denial reads the file once, as it starts. Without it, or with one that names no
device, there is no switch and every KEY_WAKEUP wakes. Off, Denial drops that
device's key: the panel stays dark. The touch controller goes on listening, and
a tap in system suspend still wakes the system, which goes back to sleep on its
own.

`power.doubleTapToSleep` is the other way round, a double tap on home or the
lock screen that turns the screen off. It is the shell's own and needs nothing
from the device.

## The platform's part

The board's persistent platform setup must enable double-tap decoding in the
touch controller before the screen-off transition. Full system suspend wake
needs separate validation.

## Synaptics S3910 (aston, nx809j, pudding)

The `synaptics_tcm_gesture` input reports the double tap as KEY_WAKEUP. The
kernel follows the DRM panel: display-off enters S3910 wakeup-gesture mode
with the double-tap mask and screen-off TOUCH_HOLD; display-on restores
normal mode and screen-on TOUCH_HOLD. Each volatile setting is read back. FOD
down/up is reported as physical contact through the touchscreen node with
firmware coordinates; it does not emit a wake key or grant authentication.

The touchscreen SPI device exposes `gesture_state` counters and verified mode
state, and its `power/wakeup` controls system wake. A PM wake IRQ retains gesture
sleep across system suspend, without resetting the controller on wake. Physical
double-tap, FOD, and full system-suspend tests must be recorded separately from
ordinary screen-off testing.
