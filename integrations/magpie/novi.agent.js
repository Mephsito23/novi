// Magpie writes the model ID and restores the previous keys on disconnect.
export const agent = {
  id: "novi",
  name: "novi",
  icon: "data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCA2NCA2NCI+PHJlY3Qgd2lkdGg9IjY0IiBoZWlnaHQ9IjY0IiByeD0iMTQiIGZpbGw9IiMxMzIxMzgiLz48cGF0aCBkPSJNMTYgNDZWMThsMjMgMjhWMTgiIGZpbGw9Im5vbmUiIHN0cm9rZT0iIzc3ZjNjNSIgc3Ryb2tlLXdpZHRoPSI2IiBzdHJva2UtbGluZWpvaW49InJvdW5kIiBzdHJva2UtbGluZWNhcD0icm91bmQiLz48Y2lyY2xlIGN4PSI1MCIgY3k9IjQ2IiByPSI0IiBmaWxsPSIjZmZmIi8+PC9zdmc+",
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
