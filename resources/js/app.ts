import { mount } from "svelte";
import "./design-system/theme/tokens.css";
import "./design-system/theme/components.css";
import "./design-system/custom/theme-toggle/theme-toggle.css";
import "../css/app.css";
import "../css/editor.css";
import App from "./pages/App.svelte";

// The server renders one Inertia page, `App`, and nothing else. The app mounts itself into it and
// keeps its own router over the location hash; it reads and writes everything through the API.
mount(App, { target: document.getElementById("app")! });
