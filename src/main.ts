import "@fontsource-variable/jetbrains-mono";
import "./tokens.css";
import { createApp } from "vue";
import { openMdLinks } from "./markdown";
import App from "./App.vue";
import { installZoom } from "./zoom";

installZoom();

createApp(App).mount("#app");
openMdLinks();
