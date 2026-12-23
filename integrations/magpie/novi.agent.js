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

// Match src/ui.rs::logo on a dark background. Draw the Braille dots directly
// so the icon doesn't depend on the fonts available in Magpie's webview.
function welcomeIcon() {
  const rows = [
    ["   ⢀⢆    ⢀⠖⢲", "   cd    uvx"],
    ["   ⢸⠘⡄   ⡎⠔⠁", "   bef   tzy"],
    ["   ⡎ ⢣  ⢸", "   9 h  r"],
    ["   ⡇ ⠘⡄ ⡇", "   7 ij q"],
    ["⣰⠋⢸   ⢣⢰⠁", "106   kop"],
    ["⠳⠤⠃   ⠘⠎", "234   lm"],
  ]
  const stops = [
    [255, 196, 46], [255, 138, 42], [255, 74, 74], [255, 77, 141],
    [212, 61, 208], [122, 77, 255], [58, 120, 255], [34, 195, 243],
  ]
  const bits = [1, 8, 2, 16, 4, 32, 64, 128]
  let dots = ""
  for (const [y, [row, along]] of rows.entries()) {
    for (let x = 0; x < row.length; x++) {
      if (row[x] === " ") continue
      const t = parseInt(along[x], 36) / 5
      const i = Math.min(Math.floor(t), stops.length - 2)
      const rgb = stops[i].map((a, j) => Math.round(a + (stops[i + 1][j] - a) * (t - i)))
      const cell = row.charCodeAt(x) - 0x2800
      for (const [k, bit] of bits.entries()) {
        if (!(cell & bit)) continue
        const cx = 2.5 + x * 2 + k % 2
        const cy = 2.5 + y * 4 + Math.floor(k / 2)
        dots += `<circle cx="${cx}" cy="${cy}" r=".65" fill="rgb(${rgb})"/>`
      }
    }
  }
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 28 28"><rect width="28" height="28" rx="6" fill="#132138"/>${dots}</svg>`
  return "data:image/svg+xml;base64," + btoa(svg)
}
