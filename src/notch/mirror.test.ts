import { test } from "node:test";
import assert from "node:assert/strict";
import { registerHooks } from "node:module";

// Stand in for the page and native bridge, like row/measure.test.ts. In WebView2 a live-document
// clone of an image followed by removing its src can keep the entire detached notch alive.
const moduleUrl = new URL("./mirror.ts", import.meta.url).href;
registerHooks({
  resolve(specifier, context, next) {
    return context.parentURL === moduleUrl ? { url: import.meta.url, shortCircuit: true } : next(specifier, context);
  },
});

export const isNative = true, noWinApis = false;
export const monitors = { use: () => ["primary", "secondary"] };
export const settings = { use: () => ({ display: { monitorMode: "all" } }) };
let stop = () => {}, tick = () => {}, changed = () => {}, resized = () => {};
export function useEffect(start: () => () => void) { stop = start(); }
const sent: { html: string; images: string[] | null }[] = [];
export const display = { mirror: (picture: typeof sent[number]) => sent.push(picture) };

const cover = "data:image/png;base64,AA==";
let copies = 0, x = 300, width = 160, height = 30, panel = false;
let content: { style: { opacity: string } } | null = null;
const hit = { getBoundingClientRect: () => ({ x, y: 0, width, height }) };
const root = {
  querySelector: (selector: string) => {
    if (selector === "[data-notch-hit]") return hit;
    if (selector === "[data-open-panel]") return panel;
    if (selector === "[data-mirror-content]") return content;
    return null;
  },
  cloneNode: () => assert.fail("Images must never start loading in the live document"),
};
const inert = {
  importNode(source: unknown, deep: boolean) {
    assert.equal(source, root);
    assert.equal(deep, true);
    copies++;
    const attrs = new Map([["src", cover]]);
    const image = {
      getAttribute: (name: string) => attrs.get(name),
      setAttribute: (name: string, value: string) => attrs.set(name, value),
      removeAttribute: (name: string) => attrs.delete(name),
    };
    return {
      querySelectorAll: (selector: string) => selector === "img" ? [image] : [],
      get outerHTML() { return JSON.stringify([...attrs]); },
    };
  },
};

test("mirror snapshots use an inert document, skip idle ticks and keep changed hit zones and images in sync", async () => {
  let disconnected = 0, cleared = false;
  Object.assign(globalThis, {
    document: {
      createElement(tag: string) {
        assert.equal(tag, "template");
        return { content: { ownerDocument: inert } };
      },
      documentElement: { style: { cssText: "" }, dataset: {}, lang: "en", dir: "ltr" },
    },
    window: {
      addEventListener() {}, removeEventListener() {},
      setInterval(run: () => void, ms: number) { tick = run; assert.equal(ms, 250); return 1; },
      clearInterval(id: number) { cleared = id === 1; },
    },
    MutationObserver: class {
      constructor(onChange: () => void) { changed = onChange; }
      observe() {}
      disconnect() { disconnected++; }
    },
    ResizeObserver: class {
      constructor(onResize: () => void) { resized = onResize; }
      observe() {}
      disconnect() { disconnected++; }
    },
  });
  const { useMirror } = await import("./mirror.ts");
  useMirror({ current: root as unknown as HTMLElement }, true);
  assert.deepEqual(sent[0].images, [cover]);
  assert.equal(sent[0].html, JSON.stringify([["data-mirror-img", "0"]]));
  for (let i = 0; i < 100; i++) tick();
  assert.equal(copies, 1);
  changed(); changed(); tick();
  assert.equal(copies, 2);
  assert.equal(sent.length, 1);
  panel = true; changed(); tick();
  assert.equal(copies, 2);
  panel = false; changed(); tick();
  assert.equal(copies, 3);
  x++; resized(); tick();
  assert.equal(sent.length, 2);
  assert.equal(sent[1].images, null);
  // A morphing hit zone skips ticks until its size settles across two ticks.
  width = 325; height = 39; resized(); tick();
  assert.equal(sent.length, 2);
  width = 309; height = 27; tick();
  assert.equal(sent.length, 2);
  tick();
  assert.equal(sent.length, 3);
  // Content fading in at opacity < 1 is skipped until fully visible.
  width = 309; height = 27; x++;
  content = { style: { opacity: "0" } };
  changed(); tick();
  assert.equal(sent.length, 3);
  content.style.opacity = "0.5";
  tick();
  assert.equal(sent.length, 3);
  content.style.opacity = "1";
  tick();
  assert.equal(sent.length, 4);
  stop();
  assert.equal(disconnected, 2);
  assert.ok(cleared);
});
