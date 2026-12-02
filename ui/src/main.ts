import './style.css';
import './wa';
import { createView } from './view';
import { startApp } from './start';
import { mountDevBanner } from './dev-banner';
import { mountUpdateBanner } from './update-banner';

const app = document.getElementById('app')!;
// Above the views, so the notice is visible on every page and survives a page or language switch.
mountDevBanner(document.getElementById('dev-banner')!);
mountUpdateBanner(document.getElementById('update-banner')!);
void startApp(app, createView(app));
