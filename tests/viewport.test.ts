// @vitest-environment happy-dom

import { afterEach, expect, it, vi } from "vitest";
import { initializeViewport } from "../web/src/lib/viewport";

const root = document.documentElement;
let dispose: () => void;

function setup() {
  const viewport = Object.assign(new EventTarget(), { width: 390, height: 844, offsetTop: 0, scale: 1 });
  vi.stubGlobal("visualViewport", viewport);
  document.body.innerHTML = '<div class="composer"><textarea></textarea></div><input>';
  dispose = initializeViewport();
  return viewport;
}

afterEach(() => {
  dispose();
  document.body.replaceChildren();
  vi.unstubAllGlobals();
});

it("fits the shell to the visible area, ignores zoom and releases listeners on disposal", () => {
  const viewport = setup();
  expect(root.style.getPropertyValue("--app-height")).toBe("844px");
  viewport.height = 462.2;
  viewport.dispatchEvent(new Event("resize"));
  viewport.offsetTop = 31;
  viewport.dispatchEvent(new Event("scroll"));
  expect(root.style.getPropertyValue("--app-top")).toBe("31px");
  viewport.scale = 2;
  viewport.height = 231;
  viewport.dispatchEvent(new Event("resize"));
  expect(root.style.getPropertyValue("--app-height")).toBe("462px");
  dispose();
  viewport.scale = 1;
  viewport.dispatchEvent(new Event("resize"));
  expect(root.style.getPropertyValue("--app-height")).toBe("");
  expect(root.style.getPropertyValue("--app-top")).toBe("");
});

it("only frees header space for a substantial keyboard resize with composer focus", () => {
  const viewport = setup();
  const editor = document.querySelector("textarea")!;
  const resize = (height: number) => {
    viewport.height = height;
    viewport.dispatchEvent(new Event("resize"));
  };
  editor.focus();
  resize(770);
  expect(root.dataset.keyboard).toBeUndefined();
  resize(430);
  expect(root.dataset.keyboard).toBe("open");
  document.querySelector("input")!.focus();
  expect(root.dataset.keyboard).toBeUndefined();
  editor.focus();
  expect(root.dataset.keyboard).toBe("open");
  resize(844);
  expect(root.dataset.keyboard).toBeUndefined();
  viewport.width = 667;
  resize(375);
  expect(root.dataset.keyboard).toBeUndefined();
  viewport.width = 1024;
  resize(800);
  resize(400);
  expect(root.dataset.keyboard).toBeUndefined();
});
