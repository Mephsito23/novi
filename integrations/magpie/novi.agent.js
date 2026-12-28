// Magpie writes the model ID and restores the previous keys on disconnect.
export const agent = {
  id: "novi",
  name: "novi",
  icon: welcomeIcon(),
  bin: "novi",
  dir: "~/.novi",
  config: "~/.novi/config.json",
  library: {
    skills: "~/.novi/skills",
    mcp: "~/.novi/config.json",
    mcpFormat: "cursor",
  },
  model: "model",
  merge: ["gateway"],
  ua: ["novi"],
  effort: true,
  notice: "Restart novi to read the new model from ~/.novi/config.json.",
}

export function connect({ gateway, model }) {
  return {
    provider: "openai-responses",
    "gateway.api_base": gateway.v1,
    "gateway.api_key_env": "NOVI_MAGPIE_KEY",
    context_window: Number.isSafeInteger(model.context) && model.context > 0 ? model.context : null,
  }
}

// Keep assets/novi.svg inline so the plugin works as a single file.
function welcomeIcon() {
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <title>novi</title>
  <defs>
    <linearGradient id="left" x2="0" y2="1">
      <stop offset="0" stop-color="#087caa"/>
      <stop offset="1" stop-color="#51f4da"/>
    </linearGradient>
    <linearGradient id="right" x2="0" y2="1">
      <stop offset="0" stop-color="#be9bff"/>
      <stop offset="1" stop-color="#513ace"/>
    </linearGradient>
    <linearGradient id="fold" x2="1" y2="1">
      <stop offset="0" stop-color="#86ffec"/>
      <stop offset=".5" stop-color="#61c2ff"/>
      <stop offset="1" stop-color="#a58aff"/>
    </linearGradient>
  </defs>
  <rect width="64" height="64" rx="15" fill="#101529"/>
  <path fill="url(#left)" d="M16 17 8 52h7q5 0 6-5l6-27Z"/>
  <path fill="url(#right)" d="M48 47l8-35h-7q-5 0-6 5l-6 27Z"/>
  <path fill="url(#fold)" d="M16 17c1.2-5.5 8.3-6.8 11.4-2L48 47c-1.2 5.5-8.3 6.8-11.4 2Z"/>
</svg>`
  return "data:image/svg+xml;base64," + btoa(svg)
}
