import "./styles.css";
import { mount } from "svelte";
import "@fontsource-variable/inter/wght.css";
import App from "./App.svelte";

mount(App, {
  target: document.getElementById("app")!
});
