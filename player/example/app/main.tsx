import { StrictMode } from "react"
import { createRoot } from "react-dom/client"

import { App } from "./app"
import "./index.css"

const asked = new URLSearchParams(location.search).get("theme")
const dark = asked ? asked === "dark" : matchMedia("(prefers-color-scheme: dark)").matches
document.documentElement.classList.toggle("dark", dark)

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>
)
