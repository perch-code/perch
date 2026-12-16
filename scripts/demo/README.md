# Update the README demo

The [README](../../README.md) embeds [this silent WebP](../../docs/perch-demo-small.webp).
You can rebuild it without running Perch or connecting to a forge.

Use Node.js 20+ and npm. The full build also needs a C++17 compiler,
`pkg-config` and the libwebp development files. On macOS, use the Xcode
command-line tools and `brew install pkg-config webp`. On Debian or Ubuntu,
install `build-essential pkg-config libwebp-dev`.

From the repository root, run

```sh
cd scripts/demo
npm ci
npm run preview
npm run preview -- 56.3
npm run build
```

Each preview writes `target/demo/preview.png` at the repository root. With
no arguments you get one labeled frame per scene. Pass one time in seconds
for an actual-size frame, or several to compare moments side by side.
Previews leave the README asset alone.

The build checks that the complete animation decodes, loops and has the
expected duration before replacing the WebP. Check in the updated WebP with
any changed inputs. The current cut is 90 seconds at 896 × 504 and 20 fps.
If the build reports more than 5 MB, lower `motionQuality` in
[render.mjs](render.mjs) and rebuild.

## Refresh the UI

1. Replace the relevant [tour capture](../../website/img/tour/) or
   [worktree crop](../../website/img/work-light.png). These images also
   appear on the website. On macOS, [screenshot.sh](../screenshot.sh)
   captures the running Perch window as a PNG. Use a WebP for the tour.
2. Check the `captures` table in [drawing.mjs](drawing.mjs). Most shots
   use a 2760 × 1760 window. If the size changes, update its dimensions
   there and adjust the crops in [scenes.mjs](scenes.mjs).
3. Preview the affected scenes. The first four numbers after the name in
   `shot(name, sx, sy, width, height, x, y, scale)` select a rectangle in
   the capture. The remaining arguments place it on the 1600 × 900 design
   canvas. Check the highlights and cursor positions when a control moves.

## Add a feature

The list at the top of [scenes.mjs](scenes.mjs) controls order and timing.
For example, add a function that uses the existing dark review capture.

```js
function reviewers(t) {
  bg('dusk');
  head(t, 0, 'Choose your ', 'reviewers.', 130);
  windowUI('review', 500, 170, 600, 0, 1804, 94, 860, 986);
}
```

Insert `{ draw: reviewers, duration: 4, keys: [0.8], enter: swipe() },`
before the closing scene. Scene times are local seconds. The renderer
shifts later scenes automatically. Shorten another scene by four seconds
to keep the demo at 1:30. Use `keys` for moments when text settles so the
[encoder](encode.cpp) refreshes the whole frame at higher quality.
