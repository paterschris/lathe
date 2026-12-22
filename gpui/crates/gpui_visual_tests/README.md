# gpui_visual_tests

A catalog of scenes that GPUI renders to images with each platform's real text system and
headless renderer: Metal on macOS, Direct3D 11 on Windows and wgpu on Linux. Use it to see how a
change affects rendering, and how rendering differs between platforms.

Every scene is a labelled grid in which each cell varies one input, such as a corner radius, a
font size or a scale factor, over a checkerboard with tick marks on whole device pixels. Each
scene's description in `src/scenes/` says what correct output looks like, so a reader can tell
an expected platform difference from a bug.

## Render the catalog

```sh
cargo run -p gpui_visual_tests --features test-support --release --bin render_scenes
```

This writes `target/visual-scenes/<os>/<scene>[.<frame>]@<scale>x-<backdrop>.png` for every
scene at scale factors 1, 1.25, 1.5 and 2 on a light and a dark backdrop, except where a
scene's variants in `catalog()` leave out images that would repeat others, and a
`manifest.json` that lists the images with each scene's description and the platform they
came from. Narrow the run with `--scene NAME`, `--scale FACTOR` and `--backdrop light|dark`,
each of which may repeat, and choose the directory with `--out DIR`.

## The daily comparison

The Visual workflow (`.github/workflows/visual.yml`) runs once a day on `main`, not on pull
requests or the merge queue. It runs this crate's tests, renders the catalog on Linux, macOS and
Windows, and uploads each platform's images as a `visual-scenes-<os>` artifact. Then
`compare_scenes` compares them with a baseline in two ways:

- Each platform's images with the same platform's baseline images. Rendering is deterministic,
  so any pixel that changed by more than 2 in a channel fails.
- Each pair of platforms with each other. Platforms antialias text differently, so their images
  never match. Instead, the share of pixels that differ between two platforms by more than 32 in
  a channel is compared with the same share in the baseline, and fails when it grew by more
  than 0.1% of the image: a change that made the platforms less alike.

New and removed images are reported without failing. The job summary lists every difference
along with each platform's commit and runner image, since a runner image update can change
pixels without any change to GPUI. The `visual-report` artifact holds `report.json` and the
baseline, current and difference images behind each comparison failure. Invariant failures
have a separate `visual-invariants-<os>` artifact with the expected and actual images and,
when their dimensions match, the difference image.

The baseline changes only when someone promotes a run's images. After checking a run's
differences, start the Visual workflow by hand with `promote_run` set to that run's ID, which
the run's summary names. Every run uploads the baseline it compared against as its own
`visual-baseline` artifact, kept for a week, so the baseline lives on as long as the daily run
keeps running. If every copy has expired, the images of the newest run that passed become the
baseline, since they matched the baseline of their day; those are kept for 30 days. Before the
first baseline exists, the workflow saves the images only if every platform passes its tests
and renders. The job summary and `report.md` say whether the upload succeeded.

To compare two sets of images locally, put each platform's directory under one directory per
set and run:

```sh
cargo run -p gpui_visual_tests --release --bin compare_scenes -- --baseline DIR --current DIR --out DIR
```

`compare_scenes` doesn't need the `test-support` feature, so it builds without GPUI.

## The site

After each run on main, the Visual workflow publishes a site to GitHub Pages, at
<https://zed-industries.github.io/gpui/>. It shows:

- The runs whose reports are still kept, with charts of failing findings per run and of how
  much the platforms differ from each other, averaged over all images.
- Each run's findings, with the baseline, current and difference images side by side, as a
  swipe, blinking, or as a difference computed in the browser at a tolerance you choose.
- An Images browser for the whole suite. Compare selected platforms in the newest run or
  the baseline, each platform against its baseline, or any two render sets. Show originals,
  differences, both, swipe or blink. Click an image to inspect a pair, step through the
  filtered results with the arrows and press Escape to return to the same scroll position.

The browser filters and sorts each image by its worst selected pair. Only identical means
all selected pairs match at the chosen tolerance. Missing images and size mismatches count
as differences. The URL includes the query and focused image. The site build writes a
histogram of maximum channel differences per pair to `data/comparisons.json`, so changing
tolerance doesn't require downloading the whole suite of PNGs.

`.github/scripts/visual-site.sh` builds the site from the pages in `site/` and the artifacts of
the runs on main that GitHub still keeps. Older runs keep only their `report.json` once the
site holds 600 MB of images. To try the pages locally, install Pillow with
`python3 -m pip install -r .github/scripts/visual-site-requirements.txt` in a virtual
environment, then run the script with `GH_TOKEN` and
`GITHUB_REPOSITORY` set, and serve the directory it wrote, for example with
`python3 -m http.server`.

## Invariant tests

`cargo test -p gpui_visual_tests` checks properties that hold without a reference image. These
tests are slow, so only the daily Visual workflow runs them in CI:

- Rendering a scene twice gives identical images.
- Moving a scene by whole device pixels moves its pixels, within a small tolerance for gradient
  dithering and path rasterization.
- A scene drawn as a cached view, reusing its paint from the frame before, looks the same as
  one painted anew.
- Filling the sprite atlas with large images between two renders of a scene doesn't change it.

On a failure, the images and a difference image are written under `target/tmp/visual_invariants`.

`tests/fonts.rs` checks that the bundled fonts cover every script sample, and that characters
they don't cover draw with the tofu font described below. `tests/compare.rs` tests
`compare_scenes`'s comparison on small generated images.

## Fonts

Scenes draw text only with fonts in the repository: IBM Plex Sans and Lilex from
`assets/fonts`, the `GpuiTest*` fonts from `crates/gpui/test_fonts`, and, in `fonts/`, the
Noto fonts for Arabic, Hebrew, Devanagari and CJK text (see `fonts/noto/README.md`). Native
text falls back through the Noto fonts to `GpuiVisualTofu`, which draws every character
as a crossed box. A character no bundled font covers therefore shows as that box instead of in
whatever font the machine has. `fonts/make_tofu_font.py` generates the tofu font.

SVG text uses the same registered fonts as native text. The `sprites` scene lists Lilex
after IBM Plex Sans in `font-family` so `│` (U+2502) falls back to Lilex rather than a
system font. Its two `Å│Å` samples should be identical.

The CJK font is 16 MB, so it isn't in the repository. Download it once before rendering or
running the tests:

```sh
bash crates/gpui_visual_tests/fonts/fetch-cjk-font.sh
```

The script fetches the unmodified file from a pinned commit of noto-cjk and checks its SHA-256.
Without it, rendering and the tests fail with a message naming the script.

## Adding a scene

Add a function returning a `SceneSpec` to the module in `src/scenes/` it fits, and list it in
`catalog()` in `src/scenes.rs`. A scene renders at every scale factor on both backdrops unless
its `Variants` there say otherwise. Leave out the dark backdrop for scenes that draw only
shapes, which blend the same way on both, and keep it for text, whose contrast depends on its
color. Use only the bundled fonts, images generated or decoded from bytes in the crate, and no network or
system resources, so that every machine renders the scene alike. Give the scene several
`Frame`s to capture interaction states or animation steps, driven by real input events and the
test scheduler's clock.
