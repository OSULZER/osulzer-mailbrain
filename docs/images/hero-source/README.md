# Hero image source

`hero.html` is rendered with headless Chrome, from this folder:

```
chrome --headless=new --hide-scrollbars --window-size=1280,640 --force-device-scale-factor=2 --virtual-time-budget=5000 --screenshot=../hero.png hero.html
chrome --headless=new --hide-scrollbars --window-size=1280,640 --force-device-scale-factor=1 --virtual-time-budget=5000 --screenshot=../social-preview.png hero.html
```

- Factor 2 gives `docs/images/hero.png` (2560×1280, README), factor 1 the 1280×640 social preview
  (`docs/images/social-preview.png`). Chrome needs network access for the Google Fonts;
  `--virtual-time-budget` gives them time to load.
- On Windows Chrome is `"C:\Program Files\Google\Chrome\Application\chrome.exe"`; some builds want an
  absolute `file:///` URL for `hero.html` and an absolute `--screenshot` path.
- `app-overview.png` is the real UI rendered with invented demo data (see `demo/README.md`).
- The "Claude Code" card shows mails from the same demo data (`demo/demo-data.ts`).
- `icon.png` is `src-tauri/icons/icon.png`; `osulzer-logo.png` is the OSULZER wordmark from the
  imageoptimizer hero.
- Layout, fonts and colours follow the imageoptimizer hero
  (github.com/OSULZER/osulzer-imageoptimizer, `docs/images/hero-source/hero.html`).
