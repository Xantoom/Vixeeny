Fourth release candidate of Vixeeny 1.0. Please report anything that goes wrong: Settings → About → Report a problem.

## Interface

- Settings, scrolling capture and What's new now draw with native Direct2D and DirectComposition, matching Windows 11 Mica, live system accent colour and per-monitor scaling.
- Smooth wheel scrolling and gentle detent on recommended slider values in Settings.
- Updated application icon matching the Xantoom graphite tile design.

## Performance

- Smaller and lighter application binary (~40% smaller, faster startup, lower memory usage).
- JPEG XL images are now decoded with native libjxl, and the capture GPU device releases unused memory immediately after use.
- Eliminated redundant repaints on mouse movement and dropped double-clicks on rapid clicks in Settings.
