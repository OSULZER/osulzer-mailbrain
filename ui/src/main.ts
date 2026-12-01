import './style.css';
import { createView } from './view';
import { startApp } from './start';
import { mountUpdateBanner } from './update-banner';

const app = document.getElementById('app')!;
// Above the views, so the notice is visible on every page and survives a page or language switch.
mountUpdateBanner(document.getElementById('update-banner')!);
void startApp(app, createView(app));
