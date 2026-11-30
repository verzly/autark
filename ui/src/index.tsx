import { render } from "solid-js/web";
import App from "./main";
import "@xterm/xterm/css/xterm.css";
import "./style.css";

render(() => <App />, document.getElementById("root")!);
