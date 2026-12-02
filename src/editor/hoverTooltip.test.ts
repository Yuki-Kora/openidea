import { afterEach, describe, expect, it } from "vitest";
import { EditorState } from "@codemirror/state";
import { activateHover, EditorView, hasHoverTooltips, tooltips, type Tooltip } from "@codemirror/view";
import { editorHoverTooltip } from "./hoverTooltip";

let view: EditorView | null = null;
const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

function editor(source: () => Tooltip | Promise<Tooltip>) {
  const parent = document.body.appendChild(document.createElement("div"));
  view = new EditorView({
    parent,
    state: EditorState.create({
      doc: "USaveGame",
      extensions: [tooltips({ parent: document.body }), editorHoverTooltip(source)],
    }),
  });
  return view;
}

function tooltip(): Tooltip {
  return {
    pos: 0,
    end: 9,
    create: () => {
      const dom = document.createElement("div");
      dom.className = "hover-lifecycle-test";
      dom.textContent = "USaveGame documentation";
      return { dom };
    },
  };
}

afterEach(() => {
  view?.destroy();
  view = null;
  document.body.replaceChildren();
});

describe("editor hover lifecycle", () => {
  it("discards documentation returned after the pointer leaves the editor", async () => {
    let resolve!: (tooltip: Tooltip) => void;
    const v = editor(
      () =>
        new Promise<Tooltip>((done) => {
          resolve = done;
        }),
    );
    activateHover(v, 2, 1);
    v.dom.dispatchEvent(new MouseEvent("mouseleave", { relatedTarget: document.body }));
    resolve(tooltip());
    await settle();
    expect(hasHoverTooltips(v.state)).toBe(false);
  });

  it("closes documentation when the application loses focus", async () => {
    const v = editor(tooltip);
    activateHover(v, 2, 1);
    await settle();
    expect(hasHoverTooltips(v.state)).toBe(true);
    window.dispatchEvent(new Event("blur"));
    expect(hasHoverTooltips(v.state)).toBe(false);
  });

  it.each(["mousedown", "mousemove", "scroll", "keydown"])("closes on outside %s events", async (type) => {
    const v = editor(tooltip);
    activateHover(v, 2, 1);
    await settle();
    expect(hasHoverTooltips(v.state)).toBe(true);
    const event =
      type === "keydown"
        ? new KeyboardEvent(type, { key: "ArrowDown", bubbles: true })
        : new MouseEvent(type, { bubbles: true });
    document.body.dispatchEvent(event);
    expect(hasHoverTooltips(v.state)).toBe(false);
  });

  it("discards a late answer after blur and allows a new hover after returning", async () => {
    let resolve!: (tooltip: Tooltip) => void;
    const v = editor(
      () =>
        new Promise<Tooltip>((done) => {
          resolve = done;
        }),
    );
    activateHover(v, 2, 1);
    window.dispatchEvent(new Event("blur"));
    resolve(tooltip());
    await settle();
    expect(hasHoverTooltips(v.state)).toBe(false);
    v.contentDOM.dispatchEvent(new MouseEvent("mousemove", { bubbles: true }));
    activateHover(v, 2, 1);
    resolve(tooltip());
    await settle();
    expect(hasHoverTooltips(v.state)).toBe(true);
  });

  it("keeps the hover while selecting, copying and scrolling within its body-parented popup", async () => {
    const v = editor(tooltip);
    activateHover(v, 2, 1);
    await settle();
    const dom = document.querySelector<HTMLElement>(".hover-lifecycle-test")!;
    expect(dom.closest(".cm-editor")).toBeNull();
    v.dom.dispatchEvent(new MouseEvent("mouseleave", { relatedTarget: dom }));
    dom.dispatchEvent(new MouseEvent("mousemove", { bubbles: true }));
    dom.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    dom.dispatchEvent(new KeyboardEvent("keydown", { key: "c", ctrlKey: true, bubbles: true }));
    dom.dispatchEvent(new Event("scroll"));
    expect(hasHoverTooltips(v.state)).toBe(true);
    dom.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(hasHoverTooltips(v.state)).toBe(false);
  });

  it.each(["selection", "edit"])("closes when the %s changes and discards pending results", async (kind) => {
    const v = editor(tooltip);
    activateHover(v, 2, 1);
    await settle();
    expect(hasHoverTooltips(v.state)).toBe(true);
    v.dispatch(kind === "selection" ? { selection: { anchor: 3 } } : { changes: { from: 0, insert: " " } });
    expect(hasHoverTooltips(v.state)).toBe(false);
  });

  it("does not reopen when a response arrives after the editor was destroyed", async () => {
    let resolve!: (tooltip: Tooltip) => void;
    const v = editor(
      () =>
        new Promise<Tooltip>((done) => {
          resolve = done;
        }),
    );
    activateHover(v, 2, 1);
    v.destroy();
    view = null;
    resolve(tooltip());
    await settle();
    expect(document.querySelector(".hover-lifecycle-test")).toBeNull();
  });

  it("discards a pending hover after a modifier is pressed and released", async () => {
    let resolve!: (tooltip: Tooltip) => void;
    const v = editor(
      () =>
        new Promise<Tooltip>((done) => {
          resolve = done;
        }),
    );
    activateHover(v, 2, 1);
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Control", ctrlKey: true }));
    window.dispatchEvent(new KeyboardEvent("keyup", { key: "Control" }));
    resolve(tooltip());
    await settle();
    expect(hasHoverTooltips(v.state)).toBe(false);
  });
});
