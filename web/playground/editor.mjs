const tokens = /\/\/.*|"(?:[^"\\]|\\.)*"|[\p{L}_][\p{L}_0-9]*|\d+(?:\.\d+)?|[:=+*/<>-]+/gu;
function tokenClass(text, after) {
  if (text.startsWith("//")) return "comment";
  if (text.startsWith('"')) return "str";
  if (/^\d/.test(text)) return "num";
  if (/^[:=+*/<>-]/.test(text)) return "op";
  if (/^\s*\(/.test(after)) return "fn";
  return "id";
}

export function editor(source, gutter, highlighted, location) {
  function position() {
    const left = source.value.slice(0, source.selectionStart).split("\n");
    location.textContent = "Ln " + left.length + ", Col " + (Array.from(left.at(-1)).length + 1);
  }
  function scroll() {
    highlighted.style.transform = "translate(" + (-source.scrollLeft) + "px," + (-source.scrollTop) + "px)";
    gutter.style.transform = "translateY(" + (-source.scrollTop) + "px)";
  }
  function paint(errorLine) {
    highlighted.replaceChildren();
    gutter.replaceChildren();
    const lines = source.value.split("\n");
    // For very large pastes keep the editor plain and responsive.
    const plain = source.value.length > 12_000 || lines.length > 500;
    if (plain) {
      highlighted.textContent = source.value;
      gutter.textContent = lines.map((_, i) => i + 1).join("\n");
    } else {
      lines.forEach((line, i) => {
        const number = document.createElement("span");
        const code = document.createElement("span");
        number.textContent = String(i + 1);
        if (errorLine === i + 1) code.className = number.className = "mark";
        let last = 0;
        for (const found of line.matchAll(tokens)) {
          const value = found[0];
          const token = document.createElement("span");
          code.append(line.slice(last, found.index));
          last = found.index + value.length;
          token.className = tokenClass(value, line.slice(last));
          token.textContent = value;
          code.append(token);
        }
        code.append(line.slice(last));
        highlighted.append(code, "\n");
        gutter.append(number, "\n");
      });
    }
    scroll();
    position();
  }
  function jump({ line, column }) {
    if (!line) return;
    const lines = source.value.split("\n");
    const offset = lines.slice(0, line - 1).reduce((sum, text) => sum + text.length + 1, 0);
    const columnOffset = Array.from(lines[line - 1] ?? "").slice(0, column - 1).join("").length;
    source.focus();
    source.setSelectionRange(offset + columnOffset, offset + columnOffset + 1);
    const lineHeight = parseFloat(getComputedStyle(source).lineHeight);
    source.scrollTop = (line - 3) * lineHeight;
    source.scrollLeft = Math.max(0, (column - 10) * parseFloat(getComputedStyle(source).fontSize) * 0.6);
    position();
  }
  source.addEventListener("scroll", scroll);
  for (const event of ["selectionchange", "click", "keyup"]) source.addEventListener(event, position);
  return { paint, jump };
}
