const svgNamespace = "http://www.w3.org/2000/svg";
const svgElements = new Set([
  "svg", "g", "defs", "title", "desc", "style", "a", "use", "symbol", "marker",
  "path", "rect", "circle", "ellipse", "line", "polyline", "polygon", "text", "tspan", "textPath",
  "clipPath", "mask", "pattern", "linearGradient", "radialGradient", "stop",
]);
const svgStyles = new Set([
  "color", "fill", "fill-opacity", "fill-rule", "stroke", "stroke-width", "stroke-opacity",
  "stroke-dasharray", "stroke-dashoffset", "stroke-linecap", "stroke-linejoin", "opacity",
  "font-family", "font-size", "font-style", "font-weight", "letter-spacing", "text-anchor",
  "dominant-baseline", "alignment-baseline", "text-decoration", "paint-order", "white-space",
  "marker-start", "marker-mid", "marker-end", "clip-path", "stop-color", "stop-opacity", "max-width",
]);

let nextId = 0;
let renderQueue = Promise.resolve();

function localReference(value: string, ids: ReadonlySet<string>): boolean {
  return value.startsWith("#") && ids.has(value.slice(1));
}

function safeSvgValue(value: string, ids: ReadonlySet<string>): boolean {
  if (/\\|(?:javascript|data):/i.test(value)) return false;
  const withoutLocalUrls = value.replace(/url\(\s*(['"]?)(#[\w:.-]+)\1\s*\)/gi,
    (match, _quote: string, reference: string) => localReference(reference, ids) ? "" : match);
  return !/url\s*\(/i.test(withoutLocalUrls);
}

function safeDeclarations(style: CSSStyleDeclaration, ids: ReadonlySet<string>): string {
  return Array.from(style).map((property) => {
    const value = style.getPropertyValue(property);
    if (!svgStyles.has(property) || !safeSvgValue(value, ids)) return "";
    const priority = style.getPropertyPriority(property);
    return `${property}: ${value}${priority ? " !important" : ""};`;
  }).join("");
}

function sanitizeSvg(svg: string, id: string): SVGSVGElement {
  const parsed = new DOMParser().parseFromString(svg, "image/svg+xml");
  const root = parsed.documentElement;
  if (!(root instanceof SVGSVGElement) || root.id !== id || parsed.querySelector("parsererror")) {
    throw new Error("Invalid diagram SVG");
  }

  for (const element of root.querySelectorAll("*")) {
    if (element.namespaceURI !== svgNamespace || !svgElements.has(element.localName)) element.remove();
  }
  const ids = new Set([id, ...Array.from(root.querySelectorAll("[id]"), (element) => element.id)]);
  const scratch = document.createElement("span").style;
  for (const element of [root, ...root.querySelectorAll("*")]) {
    if (element.localName === "style") {
      const css = element.textContent ?? "";
      const sheet = new CSSStyleSheet();
      if (!/@import\b/i.test(css)) sheet.replaceSync(css);
      // Constrain Mermaid's rules to this SVG before adding them to the page.
      element.textContent = Array.from(sheet.cssRules).map((rule) => {
        if (!(rule instanceof CSSStyleRule)) return "";
        const declarations = safeDeclarations(rule.style, ids);
        return declarations ? `:is(${rule.selectorText}):where(#${id}, #${id} *){${declarations}}` : "";
      }).join("");
    }
    for (const attr of Array.from(element.attributes)) {
      const name = attr.localName.toLowerCase();
      if (name === "style") {
        scratch.cssText = attr.value;
        const declarations = safeDeclarations(scratch, ids);
        if (declarations) element.setAttribute("style", declarations);
        else element.removeAttributeNode(attr);
      } else if (name.startsWith("on") || name === "src" || name === "base" ||
          (name === "href" ? !localReference(attr.value, ids) : !safeSvgValue(attr.value, ids))) {
        element.removeAttributeNode(attr);
      }
    }
  }
  return root;
}

export function renderMermaid(source: string, dark: boolean, signal: AbortSignal): Promise<SVGSVGElement> {
  const render = renderQueue.then(async () => {
    signal.throwIfAborted();
    if (!source.trim() || source.length > 30_000) throw new Error("Invalid diagram source");
    const { default: mermaid } = await import("mermaid");
    signal.throwIfAborted();
    mermaid.initialize({
      startOnLoad: false,
      securityLevel: "strict",
      htmlLabels: false,
      suppressErrorRendering: true,
      logLevel: "fatal",
      theme: "base",
      themeVariables: {
        darkMode: dark,
        background: dark ? "#111419" : "#f4f1ea",
        primaryColor: dark ? "#233a37" : "#dcebe5",
        primaryTextColor: dark ? "#eceae4" : "#181715",
        primaryBorderColor: dark ? "#54b5a0" : "#377465",
        lineColor: dark ? "#a6a8b2" : "#59554e",
        textColor: dark ? "#eceae4" : "#181715",
      },
      secure: [
        "secure", "securityLevel", "startOnLoad", "maxTextSize", "maxEdges", "suppressErrorRendering",
        "logLevel", "htmlLabels", "dompurifyConfig", "theme", "themeVariables", "themeCSS", "fontFamily", "altFontFamily",
      ],
    });

    const id = `paraph-diagram-${++nextId}`;
    const staging = document.createElement("div");
    staging.className = "mermaid-staging";
    staging.setAttribute("aria-hidden", "true");
    document.body.append(staging);
    try {
      const { svg } = await mermaid.render(id, source, staging);
      signal.throwIfAborted();
      return document.importNode(sanitizeSvg(svg, id), true);
    } finally {
      staging.remove();
    }
  });
  renderQueue = render.then(() => undefined, () => undefined);
  return render;
}
