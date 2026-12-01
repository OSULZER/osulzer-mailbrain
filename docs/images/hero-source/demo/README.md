# Screenshot demo

This folder renders the real UI from `ui/src` in headless Chrome, with invented data only. The two
Tauri modules the UI imports are swapped for fakes, so no backend, database or mail account is
involved.

```sh
node docs/images/hero-source/demo/shoot.mjs           # all shots
node docs/images/hero-source/demo/shoot.mjs agents    # shots whose name contains "agents"
```

Needs Chrome (or Edge). Set `CHROME` to its path if it is not in a standard location.

Output (dark, 2x device pixels):

| File | View | CSS size |
| --- | --- | --- |
| `docs/images/hero-source/app-search.png` | start page, quote request opened from the activity log (for the hero) | 1100×700 |
| `docs/images/screenshot-activity.png` | the same view, wider | 1280×800 |
| `docs/images/screenshot-agents.png` | agents section right after "Add agent", stdio snippet visible | 1280×800 |
| `docs/images/screenshot-writing-style.png` | Settings → Writing style | 1280×800 |

## Files

- `vite.config.ts`: serves this folder, aliases `@tauri-apps/api/core` and `@tauri-apps/api/event`
  to the fakes. It is separate from the app's `vite.config.ts`, and nothing in `ui/src` imports from
  here.
- `fake-core.ts`: `invoke()` answers the commands the shown views call. An unknown command answers
  `null` and logs a warning once.
- `fake-event.ts`: `listen()` returns a no-op unlisten.
- `demo-data.ts`: accounts, mails, activity, MCP client and writing-style guides. All invented
  (Musterfirma GmbH, `example.com` / `example.org` / `example.net` only).
- `entry.ts`: reads `?view=search|agents|style|startup`, starts `ui/src/main.ts` and clicks through
  to that view. When it is done it sets `data-demo-ready` on `<html>`. If it fails, it shows
  "DEMO FAILED".
- `shoot.mjs`: starts the Vite server and drives Chrome over the DevTools protocol (dark color
  scheme, 2x scale). It waits for `data-demo-ready`, and a failed view stops the run.
  Chrome's `--screenshot` mode cannot be used here: it ignores the scroll position, which left the
  agents shot empty.

To preview a view in a normal browser, run `npx vite --config docs/images/hero-source/demo/vite.config.ts`
and open `http://127.0.0.1:14290/?view=agents`.
