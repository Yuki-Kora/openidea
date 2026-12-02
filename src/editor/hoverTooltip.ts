import type { Extension } from "@codemirror/state";
import {
  closeHoverTooltips,
  hasHoverTooltips,
  hoverTooltip,
  ViewPlugin,
  type EditorView,
  type HoverTooltipSource,
  type Tooltip,
  type ViewUpdate,
} from "@codemirror/view";

/** Body-parented hover popups and their pending requests share the editor's lifetime. */
const hoverLifetime = ViewPlugin.fromClass(
  class {
    generation = 0;
    enabled = true;
    private alive = true;
    private doms = new Set<HTMLElement>();
    private window: Window;
    private document: Document;

    constructor(private view: EditorView) {
      this.document = view.dom.ownerDocument;
      this.window = this.document.defaultView!;
      view.dom.addEventListener("mouseleave", this.leave);
      view.dom.addEventListener("focusout", this.focusOut);
      this.window.addEventListener("mousemove", this.move, true);
      this.window.addEventListener("mousedown", this.press, true);
      this.window.addEventListener("keydown", this.key, true);
      this.window.addEventListener("blur", this.dismiss);
      this.window.addEventListener("scroll", this.scroll, true);
      this.document.addEventListener("visibilitychange", this.visibility);
    }

    private inTooltip(target: EventTarget | null) {
      return target instanceof Node && [...this.doms].some((dom) => dom.closest(".cm-tooltip-hover")?.contains(target));
    }

    private dismiss = () => {
      this.generation++;
      this.enabled = false;
      if (hasHoverTooltips(this.view.state)) this.view.dispatch({ effects: closeHoverTooltips });
    };

    private leave = (event: MouseEvent) => {
      if (!this.inTooltip(event.relatedTarget)) this.dismiss();
    };

    private move = (event: MouseEvent) => {
      if (event.target instanceof Node && this.view.dom.contains(event.target)) this.enabled = true;
      else if (!this.inTooltip(event.target)) this.dismiss();
    };

    private press = (event: MouseEvent) => {
      if (!this.inTooltip(event.target)) this.dismiss();
    };

    private key = (event: KeyboardEvent) => {
      if (["Control", "Meta", "Shift", "Alt"].includes(event.key)) {
        this.generation++;
        return;
      }
      if (event.key === "Escape" || !this.inTooltip(event.target)) this.dismiss();
    };

    private focusOut = (event: FocusEvent) => {
      if (
        !(event.relatedTarget instanceof Node && this.view.dom.contains(event.relatedTarget)) &&
        !this.inTooltip(event.relatedTarget)
      )
        this.dismiss();
    };

    private scroll = (event: Event) => {
      if (!this.inTooltip(event.target)) this.dismiss();
    };

    private visibility = () => {
      if (this.document.hidden) this.dismiss();
    };

    update(update: ViewUpdate) {
      if (update.docChanged || update.selectionSet) {
        this.generation++;
        this.enabled = false;
      }
    }

    current(generation: number) {
      return this.alive && this.enabled && this.generation === generation && this.view.dom.isConnected;
    }

    tooltip(tooltip: Tooltip): Tooltip {
      return {
        ...tooltip,
        create: (view) => {
          const result = tooltip.create(view);
          this.doms.add(result.dom);
          const destroy = result.destroy?.bind(result);
          result.destroy = () => {
            this.doms.delete(result.dom);
            destroy?.();
          };
          return result;
        },
      };
    }

    destroy() {
      this.alive = false;
      this.generation++;
      this.view.dom.removeEventListener("mouseleave", this.leave);
      this.view.dom.removeEventListener("focusout", this.focusOut);
      this.window.removeEventListener("mousemove", this.move, true);
      this.window.removeEventListener("mousedown", this.press, true);
      this.window.removeEventListener("keydown", this.key, true);
      this.window.removeEventListener("blur", this.dismiss);
      this.window.removeEventListener("scroll", this.scroll, true);
      this.document.removeEventListener("visibilitychange", this.visibility);
      this.doms.clear();
    }
  },
);

export function editorHoverTooltip(
  source: HoverTooltipSource,
  options: Parameters<typeof hoverTooltip>[1] = {},
): Extension {
  return [
    hoverLifetime,
    hoverTooltip(
      async (view, pos, side) => {
        const lifetime = view.plugin(hoverLifetime);
        if (!lifetime?.enabled) return null;
        const generation = lifetime.generation;
        const result = await source(view, pos, side);
        if (!result || !lifetime.current(generation)) return null;
        return "pos" in result ? lifetime.tooltip(result) : result.map((tooltip) => lifetime.tooltip(tooltip));
      },
      { ...options, hideOnChange: true },
    ),
  ];
}
