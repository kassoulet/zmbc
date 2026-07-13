/**
 * Entry point for the browse-and-watch web player.
 *
 * The app uses a tiny hash router. The default route renders the browse
 * grid from `manifest.json`; `#/watch?url=...` opens the player for a
 * single capture.
 */

import "./style.css";
import { router } from "./router";
import { renderBrowse } from "./browse";
import { renderWatch } from "./watch";

const app = document.getElementById("app");
if (!app) {
  throw new Error("#app root element not found");
}

router.onRoute((path, query) => {
  app.innerHTML = "";
  if (path === "/watch") {
    const url = query.get("url");
    if (!url) {
      renderBrowse(app);
      return;
    }
    renderWatch(app, url);
  } else {
    renderBrowse(app);
  }
});
