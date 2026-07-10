/**
 * Entry point — bootstraps the zmbv.tv web player.
 */

import { Player } from "./player";
import "./style.css";

window.addEventListener("DOMContentLoaded", () => {
  new Player();
});
