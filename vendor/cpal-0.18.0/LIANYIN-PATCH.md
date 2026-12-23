# 涟音LianYin changes to CPAL

The maintained fork starts from [RustAudio/cpal at f9651d6](https://github.com/RustAudio/cpal/tree/f9651d62f7612b6d1daff798a76c9ddd97ed7b3f).
Through [211cfbc](https://github.com/shengyusi-SYS/cpal/tree/211cfbc2d814c11225d4765b62ec0a76f08a11e3)
it adds output device identification, timestamp provenance, buffer and underrun
diagnostics, and platform-specific changes to stream handling. The vendored
copy adds the Core Audio adaptations below. The Apache-2.0 license is retained.

## iOS client formats and stream timing

Changes in `src/host/coreaudio/ios/`:

- Separate the hardware default from RemoteIO's client-format capabilities.
  Advertise additional common PCM rates through 192 kHz only after native
  configuration, initialization and format readback succeed. Keep discrete
  supported rates; do not infer a continuous range or change the hardware rate.
  Converted callback buffer limits are reported as unknown, not hardware-frame
  limits. The actual open still returns native failures.
- Express session I/O and hardware latency in nanoseconds, refreshing it through
  the existing route notification owner. The audio callback only reads an atomic
  value. Calculate `Stream::buffer_size()` in client-rate frames with rounding.
- Keep macOS separate and preserve Sendspin's renderer, lease and format checks.
  This patch does not add a decoder, mixer, software resampler or playback owner.

Timing corrections adapt the iOS changes in official CPAL v0.18.2
(`e1612d5d98152f8dc2a62e1b51ef7cbf4f7f26b7`) and subsequent master
`5eadda51028b1814c9562aaf706a88db4427d788`. The API-breaking mainline update,
interruption autoresume and other unrelated changes are not imported.

Verify format conversion, perceptual synchronization and route recovery on
physical devices when changing this patch.

Remove the vendored override after the maintained fork or upstream supplies
equivalent client-format enumeration and time-unit behavior, preserving the
application's existing fork contracts and validating the replacement.

## macOS system audio capture

`cpal::platform::SystemOutputTap` creates a private global Core Audio tap on
macOS 14.2 and later. It excludes the current process and reuses CPAL's aggregate
input device. Callers can take over the captured sound when their output is ready
and restore the original sound when playback stops.
