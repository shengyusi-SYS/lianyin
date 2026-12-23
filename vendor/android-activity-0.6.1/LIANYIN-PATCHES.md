# android-activity 0.6.1

The source comes from [`be04f9d82820b423091d3f5ca24d310db023335d`](https://github.com/rust-mobile/android-activity/commit/be04f9d82820b423091d3f5ca24d310db023335d), the previous workspace pin. It includes [PR #250](https://github.com/rust-mobile/android-activity/pull/250), which forwards `PollEvent::Callback` to Winit.

[PR #254](https://github.com/rust-mobile/android-activity/pull/254) fixes the empty GameTextInput state returned before the IME initializes its text buffer. The patched callback accepts an empty buffer with a null pointer and keeps the existing selection and composition handling.

The Cargo readme path is relative to this vendored package. The upstream licenses are included.

When upgrading Winit or Android Activity, switch back to a single upstream revision once it includes both fixes and passes the Android first-focus smoke test.
