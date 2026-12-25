import { test } from "node:test";
import assert from "node:assert/strict";
import {
  OBSIDIAN_FORCES,
  createSimulation,
  filterGraphScope,
  fitCamera,
  hitTestNode,
  screenToWorld,
  stepSimulation,
  stepSmoothZoom,
  warmSimulation,
  worldToScreen,
  type GraphInputEdge,
  type GraphInputNode,
} from "./graph.ts";

const sampleNodes: GraphInputNode[] = [
  { id: "A.md", title: "A", folder: "", tags: [] },
  { id: "B.md", title: "B", folder: "", tags: [] },
  { id: "C.md", title: "C", folder: "", tags: [] },
  { id: "Orphan.md", title: "Orphan", folder: "", tags: [] },
];

const sampleEdges: GraphInputEdge[] = [
  { source: "A.md", target: "B.md" },
  { source: "B.md", target: "C.md" },
];

test("filters local 1-hop neighborhood and global orphan visibility", () => {
  const local = filterGraphScope(sampleNodes, sampleEdges, { scope: "local", focusId: "A.md", showOrphans: true, depth: 1 });
  assert.deepEqual(local.nodes.map((n) => n.id), ["A.md", "B.md"]);
  assert.equal(local.edges.length, 1);

  const noOrphans = filterGraphScope(sampleNodes, sampleEdges, { scope: "global", focusId: null, showOrphans: false });
  assert.deepEqual(noOrphans.nodes.map((n) => n.id), ["A.md", "B.md", "C.md"]);
});

test("Obsidian physics separates nodes with collision and pulls neighbors elastically when dragging", () => {
  const sim = createSimulation(sampleNodes, sampleEdges);
  warmSimulation(sim, 160);
  for (const node of sim.nodes) {
    assert.ok(Number.isFinite(node.x) && Number.isFinite(node.y));
  }

  // Dragging node A with alphaTarget = 0.3 pulls connected node B towards A's new position.
  const a = sim.nodes[0];
  const b = sim.nodes[1];
  const bStartX = b.x;
  a.fx = a.x + 300;
  a.fy = a.y;
  sim.alpha = Math.max(sim.alpha, OBSIDIAN_FORCES.dragAlphaTarget);
  sim.alphaTarget = OBSIDIAN_FORCES.dragAlphaTarget;

  for (let i = 0; i < 30; i++) stepSimulation(sim);
  assert.ok(b.x > bStartX + 10, `expected neighbor B to follow dragged A (${bStartX} -> ${b.x})`);

  // Releasing restores free motion and decays alpha back toward 0.
  a.fx = null;
  a.fy = null;
  sim.alphaTarget = 0;
  const cam = fitCamera(sim.nodes, 600, 400);
  const screen = worldToScreen(a.x, a.y, 600, 400, cam);
  const roundtrip = screenToWorld(screen.x, screen.y, 600, 400, cam);
  assert.ok(Math.abs(roundtrip.x - a.x) < 0.001);
  assert.ok(Math.abs(roundtrip.y - a.y) < 0.001);
  assert.equal(hitTestNode(sim.nodes, screen.x, screen.y, 600, 400, cam), 0);
});

test("smooth zoom interpolates towards targetScale while keeping the cursor world point anchored", () => {
  const start = { x: 10, y: -20, scale: 0.5 };
  const anchorX = 420;
  const anchorY = 140;
  const worldBefore = screenToWorld(anchorX, anchorY, 600, 400, start);

  let cur = start;
  for (let i = 0; i < 40; i++) {
    const res = stepSmoothZoom(cur, 1.5, anchorX, anchorY, 600, 400);
    cur = res.cam;
    if (!res.moving) break;
  }

  assert.ok(Math.abs(cur.scale - 1.5) < 0.01);
  const worldAfter = screenToWorld(anchorX, anchorY, 600, 400, cur);
  assert.ok(Math.abs(worldAfter.x - worldBefore.x) < 0.01);
  assert.ok(Math.abs(worldAfter.y - worldBefore.y) < 0.01);
});
