# Settings screenshots

The visual test renders the desktop Settings code with the bundled fonts, egui, Glow and software Mesa. Fixtures supply a fixed build label, clock, device list and model inventory. All transcripts and paths are examples. The test needs no display or live microphone.

On Linux with `libosmesa6` installed, run the following from the repository root.

```sh
export TZ=UTC LC_ALL=C LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe LP_NUM_THREADS=1
cargo test --locked -p mumbl settings::tests::render_settings -- --ignored --exact
```

Check that one test ran. The test writes actual images to `target/settings/screens`. On a mismatch, red pixels in `diff-*.png` mark changes of more than eight levels in any channel. The threshold is one changed pixel in 4,000 to allow for software rasterizer rounding. CI uploads these images on failure.

Inspect the actuals at both supported window sizes, including the device picker, error, setup, recording, wide and scaled cases. To accept an intentional visual change after review, keep the environment above and run the update explicitly.

```sh
MUMBL_UPDATE_SNAPSHOTS=1 cargo test --locked -p mumbl settings::tests::render_settings -- --ignored --exact
```

Review the changed PNGs and rerun the comparison without the update variable. The normal workspace suite checks geometry, focus, activation and persistence without loading Mesa.
