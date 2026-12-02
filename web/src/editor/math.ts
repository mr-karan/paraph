/// <reference types="vite/client" />
import { reportChunkLoadFailure } from "../utils/chunk-load";

/** A failure whose message is safe and useful to show beside the equation. */
export class MathRenderError extends Error {}

export async function renderMath(source: string, signal: AbortSignal): Promise<HTMLElement> {
  if (!source.trim()) throw new MathRenderError("Add a LaTeX expression in Source.");
  if (source.length > 15_000) throw new MathRenderError("This equation is longer than 15,000 characters.");

  let katex: typeof import("katex").default;
  try {
    [{ default: katex }] = await Promise.all([import("katex"), import("katex/dist/katex.min.css")]);
  } catch (error) {
    reportChunkLoadFailure("Could not load the math renderer.");
    throw error;
  }
  signal.throwIfAborted();

  const container = document.createElement("div");
  try {
    katex.render(source, container, {
      displayMode: true,
      throwOnError: true,
      strict: "warn",
      trust: false,
      maxSize: 500,
      maxExpand: 1000,
      output: "htmlAndMathml",
    });
  } catch (error) {
    if (error instanceof katex.ParseError) throw new MathRenderError(error.message);
    throw error;
  }
  return container;
}
