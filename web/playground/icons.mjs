// Open paths on a 24 px grid, drawn for this interface.
const paths = {
  external: "M5 19 19 5 M8 5h11v11",
  world: "M12 2.5a9.5 9.5 0 1 0 0 19 9.5 9.5 0 1 0 0-19 M12 2.5c5 4 5 15 0 19-5-4-5-15 0-19 M3 12h18",
  sun: "M12 7a5 5 0 1 0 0 10 5 5 0 1 0 0-10M12 1v2m0 18v2M1 12h2m18 0h2M4 4l1.5 1.5m13 13L20 20M4 20l1.5-1.5m13-13L20 4",
  moon: "M20 15A9 9 0 0 1 9 4a9 9 0 1 0 11 11Z",
  file: "M5 3h9l5 5v13H5ZM14 3v5h5M9 12h6m-6 4h4",
  down: "M6 9l6 6 6-6",
  copy: "M9 8h11v13H9ZM5 16H4V3h11v1",
  play: "M6 4v16l13-8z",
  stop: "M5 5h14v14H5Z",
  book: "M3 4q6-1 9 2 3-3 9-2v15q-6-1-9 2-3-3-9-2ZM12 6v15",
  sliders: "M3 7h4m4 0h10M3 17h10m4 0h4M9 5a2 2 0 1 0 0 4 2 2 0 1 0 0-4m6 10a2 2 0 1 0 0 4 2 2 0 1 0 0-4",
  reset: "M4 4v6h6M4 10a8.5 8.5 0 1 1 1 7",
  code: "M7 7l-5 5 5 5m10-10 5 5-5 5M14 4l-4 16",
  right: "M9 6l6 6-6 6",
  chart: "M6 5v4m0 7v3M4 9h4v7H4ZM13 2v3m0 8v4M11 5h4v8h-4ZM20 7v4m0 7v4M18 11h4v7h-4Z",
  table: "M3 4h18v16H3ZM3 10h18M3 15h18M10 10v10",
  clock: "M12 3a9 9 0 1 0 0 18 9 9 0 1 0 0-18M12 7v6l4 2",
  step: "M5 5v14l10-7ZM19 5v14",
  eye: "M2 12Q12-4 22 12 12 28 2 12ZM12 9a3 3 0 1 0 0 6 3 3 0 1 0 0-6",
  check: "M4 12l5 5L20 6",
  verify: "M12 2 21 6v6c0 4-5 8-9 10-4-2-9-6-9-10V6ZM8 12l3 3 5-6",
  chip: "M5 5h14v14H5ZM9 9h6v6H9ZM9 2v3m6-3v3M9 19v3m6-3v3M2 9h3m-3 6h3M19 9h3m-3 6h3",
  x: "M6 6l12 12M6 18 18 6",
};

export function icon(name) {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("aria-hidden", "true");
  const path = document.createElementNS(svg.namespaceURI, "path");
  path.setAttribute("d", paths[name]);
  path.setAttribute("fill", name === "play" ? "currentColor" : "none");
  path.setAttribute("stroke", "currentColor");
  path.setAttribute("stroke-width", "1.75");
  path.setAttribute("stroke-linecap", "round");
  path.setAttribute("stroke-linejoin", "round");
  svg.append(path);
  return svg;
}
