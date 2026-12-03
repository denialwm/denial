# Direct scanout: build plan

The design is in [direct_scanout.md](direct_scanout.md). This is the order we
build it in: each block works and ships on its own, the next one builds on
it, and none is turned on for users before it has proved itself on a phone.
The RedMagic (Qualcomm display engine, `msm` DPU, ten hardware planes) is the
first test device; `.18` (amdgpu) follows for desktop games.

Where the cost is today (RedMagic, TikTok, Droidloom 56.5, % of one core):

| | Video playing | Swiping |
|---|---|---|
| TikTok | 19 % CPU | 41 % CPU |
| deniald | 6.2 % CPU, 10.4 % GPU | 10.1 % CPU, 17.8 % GPU |
| SurfaceFlinger | 3.1 % | 5.3 % |
| Droidloom presenter | 1.0 % | 1.2 % |
| Composer HAL | 1.2 % | 1.4 % |

GPU is the time the kernel counts deniald's GPU jobs as running: an upper
bound. Denial composing the screen is the largest cost after the app itself.

## Rules for every block

- **One switch.** `planes = off | observe | on`, and each block is turned on
  on its own. A problem on one device turns that block off; nothing is
  reverted.
- **Composed is the truth.** A plane is used only when it shows exactly the
  pixels Denial would compose. Anything uncertain is composed, as today.
- **No modeset, ever.** Every arrangement is tried with `TEST_ONLY` first.
  Entering and leaving a plane are atomic page flips without
  `ALLOW_MODESET`. On entry the composed frame on screen already shows the
  same client buffer, so nothing visible changes.
- **Slow in, fast out.** Promote once the conditions have held about half a
  second; leave on the very next frame when they break. No flapping.
- **Kill switch.** Repeated `TEST_ONLY` failures turn planes off for the
  session; a failed page flip composes that buffer's shape for the
  session. Each is logged once. Planes are on by default since
  2026-12-03; `DENIAL_PLANES=observe` or `off` composes every frame.
- **Proof per block.** The RedMagic's writeback connector (`Writeback-1`)
  captures what the display really shows; a test mode compares it with
  Stagecraft's composed frame. Each block is measured for GPU time and power
  before and after.
- **Tests on the device are the user's.** The agent builds, deploys and reads
  logs; the user plays, scrolls and reports.

## Next, in order (2026-11-30)

Measured with `phonewave/tools/phone-game-load`: Arknights: Endfield, the
same view, 60 s, both phones on battery with their panels at 120 Hz.
Against a stock Xiaomi on the same SM8850, Denial on the RedMagic used:
- 0.32 cores outside the game against 0.73;
- 7.65 GiB of RAM against 8.92, with no swap traffic;
- more GPU: 88.5 % busy against 79.6 %.

1. **Scale games on the display engine (block 4).** The largest cost left.
   Endfield renders 2386×1080 for a 2688×1216 output. Denial composes that
   buffer on the GPU: 14.7 % of the GPU, which holds it at 1200 MHz. The
   game alone uses 73.9 %.

   Measured 2026-11-30, same view and conditions, sharpened: GPU busy
   70.7 % (was 88.5 %; the Xiaomi 79.6 %), deniald no longer on the GPU;
   CPU 2.66 cores (was 2.71); RAM 7.62 GiB; flips over twice the median
   13 (was 162), p95 24.9 ms (was 33.2). The GPU clock stays at 1200 MHz:
   the game alone keeps it there.

   Done 2026-11-30. Droidloom passes Denial's output
   transform to Android as the task's fixed transform hint, so Endfield
   draws a pre-turned 1080×2386 buffer (`ROT_270`). Stagecraft maps output
   memory rows to buffer pixels through the draw and the layer's texture
   coordinates, and takes the cover when that map only crops and scales.
   TEST_ONLY accepts the compressed XB24 buffer scaled onto the whole
   panel; only the system handle's strip is still drawn above it. Loading
   screens with two or more app layers still compose.
2. **As sharp as stock.** The Xiaomi scales the same ×1.127 and looks sharp;
   the RedMagic looks soft. Find what the stock display path does (the
   DPU scaler's filter, a detail enhancer) and make the hardware scaling
   match it.

   Stock's filter and detail-enhancer values come from closed userspace.
   linux-perpetua 416 (RedMagic) exposes the scaler in debugfs
   `debug/scaler/`: filter modes, QSEED3LITE separable LUTs and directional
   weight, and the detail enhancer. Its defaults keep mainline's bilinear
   filter. Values are chosen by eye on the device.

   Done 2026-11-30 (linux-perpetua e39ccdc1530d, RedMagic kernel 418): the
   detail enhancer is on by default for every upscaled plane, with the
   hardware's reset thresholds and curves and sharpening 7/8, judged
   against the Xiaomi. Its blend field made no visible difference; the
   filter stays bilinear. Downscales and 1:1 video stay unsharpened.
3. **Even page flips.** At 120 Hz, the RedMagic's flips during Endfield fell:
   - 27 % at 8.3 ms;
   - 55 % at 16.7 ms;
   - 18 % at 25 to 33 ms.

   The Xiaomi's frames came every 16.6 ms. Count the game's own frames to
   see whether they are uneven, then make a 60 fps window flip every second
   refresh.
4. **Refresh rate follows the content.** Switch the panel when a window wants
   a rate the current mode does not divide: 120 Hz for a 60 fps game, back
   to 144 Hz after. Today Droidloom offers Android only divisors of the
   current rate, so at 144 Hz a 60 fps game runs at 48. Whether the DSI
   panels switch without a modeset decides how, given the no-modeset rule.

## Blocks

### 1. Droidloom: a lane from a layer's first frames

A new layer (TikTok makes one per video) gets its lane after the whole scene
has held its shape for 100 ms, and the app then waits up to 100 ms more for
its frames on their way to SurfaceFlinger. Each video's first 5 to 9 frames
went through SurfaceFlinger.

- SurfaceFlinger grants a lane on the layer's first direct scene. A moving
  layer no longer needs to wait: SurfaceFlinger's geometry reaches the host
  in keep records, and frames that change the scene go with `Composed`.
- The app no longer waits. On taking a grant it sends `Composed` for the
  last frame it sent SurfaceFlinger; the host settles that at once when it
  already shows that buffer, otherwise when the scene showing it lands.

Done when TikTok's video lanes start at their first frames and swiping stays
smooth.

### 2. Observe only

No plane is touched. Each frame, Denial records which client or video would
go on a plane and, when one would not, why. It tries that arrangement with
`TEST_ONLY`, which never changes the screen, and lists each plane's formats,
modifiers, scaling and stacking. A day of normal use shows how often games
and videos qualify, what stops them (shell effects, glass bars, buffer
layouts) and what the driver accepts. This can stop the plan cheaply.

### 3. A full-screen game on the primary plane, the handle above it

One opaque client buffer exactly the size of the output goes on the primary
plane. Each new game frame is a page flip: no Flutter frame, no GPU
composition. An Android game through Droidloom goes from the game over its
lane to the presenter, to Denial, to the display, with no copy. About a frame
less latency; pacing is the game's own.

On a phone the gesture handle always lies over the game, so this block
brings the first piece of block 6 with it: the shell's flat draws above the
game (the handle) are drawn by Stagecraft into a small transparent buffer of
their own, cropped to them and drawn again only when they change, and that
buffer goes on an overlay plane above the game. The screen shows exactly
what composition shows.

- **Frost stays composed.** Glass reads the game under it (the volume
  slider, frosted notifications, the control centre) and is never made flat
  for this. While any glass lies above the game, the frame is composed as
  today. A user who turns blur off gets flat surfaces, and those can go on
  the overlay too.
- **Plane budget.** The arrangement needs the primary plane, one overlay and
  the cursor plane where there is a cursor. Lower-end display engines may
  have fewer planes, or refuse two scaled or compressed planes at once.
  Nothing assumes a count: each arrangement passes `TEST_ONLY` first, the
  fallbacks go from game plus overlay, to game alone when nothing lies
  above, to composition. Block 2's log on each device shows what it takes.
- **Buffers stay held.** A game buffer on the plane goes back to the app
  only after the flip that replaces it completes.

On a desktop (`.18`) a full-screen game has nothing above it: the game alone
on the primary plane, the cursor on its plane.

### 4. Scaled games

Many phone games render at 70 to 80 % of the screen, or another aspect. The
display engine scales the buffer and leaves black bars, where `TEST_ONLY`
accepts it.

What a landscape game needs (Endfield on the RedMagic, 2026-11-30):

- **No rotation on the plane.** The DPU turns a plane 90° only on sc7280's
  inline rotator, and only for NV12. Stock Android never asks it to:
  Endfield gives SurfaceFlinger a portrait 1080×2350 buffer with
  `bufferTransform=0`, rendered pre-rotated after Android's transform hint.
  The display engine only scales it to 1220×2656 (`composition=DEVICE`).
  Under Droidloom, Android's display is the landscape window with no
  rotation, so the hint is 0 and the game renders landscape.
  - Denial sends each surface the output's transform
    (`wl_surface.preferred_buffer_transform`).
  - Droidloom's SurfaceFlinger gives a task's layers that transform hint.
  - Pre-rotated frames then reach Denial with a buffer transform that
    cancels the output's, upright on the panel. Droidloom already forwards
    each layer's transform (`set_buffer_transform`).
- **Clips that cut nothing.** Endfield's window comes with clips that each
  contain the whole output (the rotated scene's own bounds). Any clip marks a
  draw `clipped`, which refuses the cover.
- **Scaled RGB.** `Cover::direct` takes RGB only at exactly the output's
  size. Scaled covers go to `TEST_ONLY` like YCbCr ones.
- **Sharpness.** Upstream msm programs the scaler as plain bilinear
  (`DPU_SCALE_BIL`) with the detail enhancer off, so the plane alone looks
  as soft as composition. Matching the stock phone takes the kernel's QSEED
  filter (and perhaps the detail enhancer) set as the vendor driver sets it.

### 5. Buffers the display can read

Denial's DMA-BUF feedback gets a scanout tranche: the formats and modifiers
the planes take. Droidloom's allocator prefers them for game and video
buffers (Qualcomm's compressed layout, for example). Block 2 shows whether
this is needed.

### 6. The whole shell on a plane above the game

Block 3's overlay grows from the handle to everything flat the shell shows
over a game: notifications, the volume overlay and the bars when they have
no glass, so they show without leaving direct scanout. Glass still composes
(block 3's rule). More draws above mean a larger overlay buffer; the plane
budget decides, per device, through `TEST_ONLY`.

### 7. Kernel: the video's own colour conversion

The DPU always converts YUV as BT.601 limited range
(`_dpu_plane_get_csc`). Give its planes `COLOR_ENCODING` and `COLOR_RANGE`
so BT.709 and full-range video show right. Independent; needed by block 8.

### 8. Video under the screen

The video buffer goes on the bottom plane; Denial's composed screen goes
above it as block 6's buffer, transparent where the video shows. A video
frame is a page flip and no drawing. This reuses blocks 4 to 7; what is new
is the arrangement. TikTok, YouTube and video players.

### 9. Ordinary windows on planes (maybe never)

Windows that are not full screen, overlap, move or have rounded corners.
Hard, few planes, little gain on a phone. Decided after block 8 with numbers.

## How it was done

Filled in as each block lands: what changed, where, what it measured.

### 1. Lanes from a layer's first frames (2026-11-30, Droidloom 56.6)

Before it, Droidloom 56.5 kept a window's lane open through frames that go
to SurfaceFlinger (patch 0045, lane record `Composed`). Block 1 is patch
0046 and the presenter, Droidloom main `bd03955` and `2f8e355`:

- SurfaceFlinger grants a lane on a layer's first direct scene; the 100 ms
  scene settle no longer gates grants.
- BBQ dropped its start wait. On a grant it sends `Composed` for the last
  frame it sent SurfaceFlinger and goes on the lane at once.
- The presenter settles a `Composed` whose buffer its last scene already
  shows, and logs why it ends a lane itself.

On the RedMagic, TikTok's video lanes now start at frame 1 or 2 instead of
5 to 9, and one window lane carried 855 lane frames and 991 frames through
SurfaceFlinger without ending. The user found swiping smooth. Two of about
twenty video lanes ended at once on the host; 56.7 logs why.

### 2. Observe only (2026-11-30, Denial dev `3cef8cdc`)

`DENIAL_PLANES=off|observe`, observe by default while this block runs.
Stagecraft (`stagecraft/src/plane_candidates.rs`) records, per composed
frame, the topmost client over the whole output: its DMA-BUF, the buffer and
output pixels, and what lies above it (draws, glass, the cursor), or why it
could not go on a plane. It also records the YUV buffers a frame shows, and
logs the arrangement when it changes. deniald
(`output_scheduler/plane_probe.rs`) lists each output's planes at start and
tries each new arrangement once with `TEST_ONLY`: the cover on the primary
plane, a video on an overlay plane. A refused source off whole even pixels
is tried again on the even pixels inside it.

On the RedMagic, a few minutes with the lock screen, home, Subway Surfers and
TikTok:

- **Planes.** The CRTC can use ten: 3 primary, 2 cursor, 5 overlay, all with
  the same formats (RGB 8 and 10 bit, NV12, P010, other YUV) in `Linear` and
  `Qcom_compressed`. Each has `zpos`, `alpha`, `pixel blend mode`,
  `rotation` and `FB_DAMAGE_CLIPS`; none has `COLOR_ENCODING`,
  `COLOR_RANGE` or `SCALING_FILTER` (block 7).
- **Subway Surfers** draws at the panel's own size, 1216×2688, as `AR24
  Linear` and then `XB24 Qcom_compressed`. Both pass `TEST_ONLY` on the
  primary plane unscaled. What stops block 3: the gesture handle (two draws)
  always lies above it, now and then one more shell draw, and at times two or
  three of the game's own layers show (its menus; left composed, not worth
  chasing).
- **Lock and home.** The video wallpaper (NV12 `Linear`, 720×1280, scaled
  about 2.1× to fill) passes on the primary and on an overlay plane, under
  1 to 15 shell draws and up to 2 glass materials.
- **TikTok** opens as a shell window below the status bar, not full screen,
  so it is never a cover; the wallpaper under it stayed the topmost client
  over the whole output. No YUV buffer appeared from it: its video reaches
  Denial in another form, which matters for block 8, not before.
- **First try after start.** The wallpaper's exact crop (fractional source)
  was refused with `EINVAL` on both planes right after Denial started, and
  accepted on even pixels; after the screen came back on, the same exact
  crop was accepted. So the refusal was not the fractional crop; why the
  first try failed is not known.
- Composition today: about 59 % of frames draw a glass material.

Open before block 3: the gesture handle over a full-screen game, and the
first-try refusal.

### 3. A game on the primary plane, the handle above it (2026-11-30, Denial dev `d8e9f998`)

`DENIAL_PLANES=on`. A frame goes direct when its cover is opaque, upright,
unscaled and exactly the output, nothing frosted and no cursor lies above
it, deniald's `TEST_ONLY` accepted the arrangement, and it held 500 ms.

- **The region above.** Rather than a separate sprite buffer, Stagecraft
  draws only the region above the cover (the handle's draws, rounded out to
  32 px) into the frame's own output buffer, and that region of the output
  buffer goes on an overlay plane. Its pixels are composition's own, opaque,
  so nothing about alpha or blending can differ. With nothing above, no
  Stagecraft submit at all. The next composed frame redraws the whole
  output.
- **deniald** (`output_scheduler.rs`, `plane_probe.rs`) commits the client
  buffer on the primary plane, imported once through GBM as its opaque
  format (`AR24` as `XR24`), and the overlay region; turns the overlay off
  on the next composed frame; holds the client buffer until the flip that
  replaces it completes. Volition carries a third plane, and a direct
  commit is optional: its refusal is reported instead of failing.
- **Kill switch.** Eight refused arrangements in a row: composed for the
  session. A refused direct flip, or a buffer that cannot be shown: that
  buffer's shape (format, size, placement) composed for the session.
- **Composed while needed.** Wayland captures, Denial's screenshots and DPMS
  wakes read or commit the output buffer, so they get composed frames; idle
  VRR refreshes and cursor flips never re-commit it over a direct frame.
- **Stacking.** Every plane reports `zpos` 0 and the kernel orders ties by
  plane id: overlay 64 lies above primary 46. Confirmed by eye.
- **GEM handles.** Mesa's GL runs on the same DRM file as KMS here and
  imports the same client buffers; the kernel gives one handle per buffer
  and file. A PRIME import of our own let Mesa and Denial close each other's
  handles (`EINVAL` on close, once an EGL `BAD_ALLOC`); importing through a
  GBM device on that file leaves the handle in Mesa's table.

On the RedMagic, Subway Surfers (`XB24 Qcom_compressed`, 1216×2688, handle
in a 672×32 region on overlay 64), deniald's GPU time per second:

| | GPU |
|---|---|
| Home, video wallpaper | ~46 ms |
| Game, composed | ~150 to 290 ms |
| Game, direct | ~3.7 ms |

The user saw nothing different: handle in place, no flicker, the frosted
volume slider composed as before and the game back on its plane after it.

Droidloom stopped twice while a game switched tasks. Not this block: the
presenter released an idle closed task's targets through the endpoint,
which no longer knew it. Fixed in Droidloom main `2da4d2c` (56.8).

### Before 7 and 8: TikTok and the green wallpaper (2026-11-30, Droidloom 56.9)

While TikTok showed, even in recents, the video wallpaper turned green.
TikTok's layers declared BT.709 video with the SMPTE 170M transfer, which
Droidloom described as BT.1886. Inside a multi-layer window (Stagecraft's
native window path) Denial cannot convert a layer's colour, so the whole
output fell back to GLES composition, and the GLES path draws the NV12
wallpaper green.

Decided: SDR Android video shows as sRGB (Droidloom main `4c10ef2`), as
phone display engines show it under Android and as a plane can show it.
TikTok's layers then need no conversion and Stagecraft composes them; the
user saw the wallpaper stay right.

Still open:

- **Conversion in Stagecraft's shader.** Layers that do need a conversion
  (SD video with BT.601 primaries, Display P3 apps, HDR) still send a
  multi-layer window's whole output to GLES. Chosen over a GL copy per
  layer; after blocks 7 and 8.
- **The GLES path draws NV12 green.** `DENIAL_NO_VULKAN=1` shows whether it
  is the GLES path in general.
- **TikTok's video as its own layer.** It showed YCbCr layers once
  (12:15) and none in the next test: whether TikTok's video reaches Denial
  as a separate layer depends on what it plays. Block 8 needs it to.

### 7. The video's own colour conversion (2026-11-30, linux-perpetua `0fe120b7025b`)

The DPU's planes have `COLOR_ENCODING` (BT.601, BT.709, BT.2020) and
`COLOR_RANGE` (limited, full); the default stays BT.601 limited range, as
before. `dpu_csc_yuv2rgb` picks the matrix, bias and clamps for the 8-bit or
the 10-bit CSC block. The matrices are the standard ones rounded to the S4.9
the hardware takes; the computed BT.601 limited matrix equals the driver's
old table exactly. The RedMagic runs it from release `devices415` and every
plane lists both properties. No YCbCr plane has been shown yet: block 8 is
the first user. The other Qualcomm phones get it with their next kernel
release.

### 8. Video under the screen (2026-11-30, Denial dev `abee3a47` to `08b08731`)

A YCbCr cover goes direct as an RGB one does: the video wallpaper (NV12
720×1280, cropped and scaled about 2.1× over the panel) or a video window on
the primary plane, what lies above it on an overlay plane.

- **Colour.** The cover carries its encoding and range (`Ycbcr`): from the
  surface's colour description when it has one, else BT.709 for HD sizes and
  BT.601 below, limited range. deniald sets the primary plane's
  `COLOR_ENCODING` and `COLOR_RANGE` (block 7) in the direct commit and its
  `TEST_ONLY`; a plane without them takes BT.601 limited only.
- **Even crop.** The DPU refuses YUV sources off even pixels (`EINVAL`). The
  cover's crop rounds each edge to the nearest even pixel; the wallpaper's
  [70.47,0 649.52,1280] shows as [70,0 650,1280], a third of a source pixel
  at each side.
- **Transparent overlays.** With `DENIAL_PLANES=on`, every output buffer
  gets an `AR24` buffer of its size beside it (`Qcom_compressed` here; four
  of them, about 52 MB with render ahead). A direct frame draws only the
  draws above its cover into that buffer, cleared transparent and
  premultiplied, and the overlay plane (pixel blend `Pre-multiplied`) shows
  it over the cover. Without them, as on a transfer-fed output, the overlay
  is drawn opaque into the output buffer as in block 3, the cover's pixels
  included, and only an overlay under half the output goes direct.
- **Kept overlays.** The overlay's key hashes what decides its pixels, as
  the frost cache does: each draw above the cover with its clips, image
  content, look and filter. A frame whose key matches the overlay on screen
  draws nothing: its commit flips the primary plane only, and the overlay
  plane keeps its buffer. A video under a still shell costs no GPU work.
- **Captures.** A direct frame's output buffer is not the screen. Wayland
  captures now wait for a composed frame, as Denial's screenshots did since
  block 3; before, `grim` copied the stale buffer.
- **Glass above the cover.** With a transparent overlay, glass may lie above
  the cover when its frosts read under half the output. A frost reads the
  cover, which the overlay does not hold: the frame first draws everything
  where the frosts read into the output buffer, unseen beside the overlay,
  makes the frosts there, then draws the overlay from the draw above the
  cover, the glass sampling those frosts. The output buffer's old contents
  are discarded; the next composed frame redraws it whole anyway. Frosts of
  a view whose last frame was direct keep their images and are made again
  in them.
- **Only the glass again.** Glass over a video changes every video frame,
  so such an overlay has no key and is never kept. Each overlay buffer
  remembers instead what it holds but its frosts (`Direct::held`: the
  draws above the cover and the glass records). A frame whose buffer holds
  that draws only where its glass draws. The user checked the lock screen's
  card over the moving wallpaper: it looks right.

On the RedMagic, deniald's GPU busy time:

| | Composed | Direct |
|---|---|---|
| Home, video wallpaper, still | 4.2 % | 0.0 % |
| Home, swiping pages | 9.5 % | 5.5 % |
| TikTok playing | | 0.0 % |
| Lock screen, one notification card | 6.0 % | 3.9 % |

On the still home screen the primary plane took a new video frame every
refresh while the overlay kept one buffer. TikTok's window (one `AR24`
1216×2688 buffer from Droidloom) goes direct with the shell's nine draws
above it. The user checked the display: the shell updates over the video.

Not done or not understood:

- **Glass reading half the output or more** keeps the frame composed: the
  PIN pad, many cards. Drawing the cover twice there costs more than
  composing.
- The lock screen costs 3.9 % with only the glass drawn again, 5.3 % with
  the whole overlay drawn each frame; most of what is left is the frost's
  copy and blur, as composed.
- **One TikTok freeze.** Once, back in TikTok after other apps, Droidloom
  stopped presenting (Android went on rendering) until Denial restarted;
  input did not wake it. Not seen in observe mode, and not reproduced since.
  Frame-timeline and discarded-frame logging is on to catch it.
- A still client never gives a waiting Wayland capture its composed frame
  until something on screen changes.
