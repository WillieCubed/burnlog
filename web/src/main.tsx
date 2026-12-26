import { render } from "preact";
import { App } from "./App";
import "./styles/tokens.css";
import "./styles/base.css";
import "./styles/layout.css";
import "./styles/tables.css";
import "./styles/sessions.css";
import "./styles/charts.css";
import "./styles/tooltip.css";

render(<App />, document.getElementById("app")!);
