// Force-directed graph physics matching Obsidian's Graph View (`sim.js` parameters):
// - Barnes-Hut quadtree repulsion (strength -1000, distanceMin 30, theta 0.9)
// - Degree-weighted elastic links (distance 250, strength 1/min(degA, degB), degree bias)
// - Node collision (radius 60, strength 0.5) to prevent crowded overlaps
// - Center pull (forceX/forceY strength 0.1)
// - Velocity decay 0.6, alphaDecay 1 - 0.001^(1/300), alphaTarget 0.3 while dragging

export interface GraphInputNode {
  id: string;
  title: string;
  folder: string;
  tags: string[];
}

export interface GraphInputEdge {
  source: string;
  target: string;
}

export interface GraphNode {
  id: string;
  title: string;
  folder: string;
  tags: string[];
  degree: number;
  /** Base world radius (`max(8, min(sqrt(degree + 1) * 3, 30))`). */
  radius: number;
  x: number;
  y: number;
  vx: number;
  vy: number;
  /** Fixed drag coordinates (Obsidian `fx`/`fy`); null when free. */
  fx: number | null;
  fy: number | null;
}

export interface GraphEdge {
  source: number;
  target: number;
  strength: number;
  bias: number;
}

export interface GraphCamera {
  x: number;
  y: number;
  scale: number;
}

export interface GraphSimulation {
  nodes: GraphNode[];
  edges: GraphEdge[];
  indexById: Map<string, number>;
  neighbors: Map<number, Set<number>>;
  alpha: number;
  alphaTarget: number;
}

export const OBSIDIAN_FORCES = {
  alphaMin: 0.001,
  alphaDecay: 1 - Math.pow(0.001, 1 / 300),
  velocityDecay: 0.6,
  centerStrength: 0.1,
  linkDistance: 250,
  linkStrength: 1,
  repelStrength: -1000,
  repelDistanceMinSq: 30 * 30,
  thetaSq: 0.9 * 0.9,
  collideRadius: 60,
  collideStrength: 0.5,
  dragAlphaTarget: 0.32,
  /** Subtle ambient alpha floor so the graph breathes gently while open without freezing on interaction. */
  ambientAlpha: 0.032,
  ambientImpulse: 0.16,
} as const;

function hashStr(s: string): number {
  let h = 2166136261;
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

/** Deterministic PRNG matching d3-force's LCG jitter for exact coincident points. */
function makeJitter() {
  let seed = 1;
  return () => {
    seed = (1664525 * seed + 1013904223) % 4294967296;
    return (seed / 4294967296 - 0.5) * 1e-6;
  };
}

/** Filters notes/edges to either the full vault (optionally hiding orphans) or the local neighborhood of a focus note. */
export function filterGraphScope(
  allNodes: readonly GraphInputNode[],
  allEdges: readonly GraphInputEdge[],
  opts: { scope: "global" | "local"; focusId: string | null; showOrphans: boolean; depth?: 1 | 2 },
): { nodes: GraphInputNode[]; edges: GraphInputEdge[] } {
  const validIds = new Set(allNodes.map((n) => n.id));
  const cleanEdges = allEdges.filter((e) => e.source !== e.target && validIds.has(e.source) && validIds.has(e.target));

  if (opts.scope === "local" && opts.focusId && validIds.has(opts.focusId)) {
    const depth = opts.depth ?? 1;
    const kept = new Set<string>([opts.focusId]);
    let frontier = new Set<string>([opts.focusId]);
    for (let d = 0; d < depth; d++) {
      const next = new Set<string>();
      for (const e of cleanEdges) {
        if (frontier.has(e.source) && !kept.has(e.target)) {
          kept.add(e.target);
          next.add(e.target);
        }
        if (frontier.has(e.target) && !kept.has(e.source)) {
          kept.add(e.source);
          next.add(e.source);
        }
      }
      frontier = next;
    }
    return {
      nodes: allNodes.filter((n) => kept.has(n.id)),
      edges: cleanEdges.filter((e) => kept.has(e.source) && kept.has(e.target)),
    };
  }

  if (!opts.showOrphans) {
    const connected = new Set<string>();
    for (const e of cleanEdges) {
      connected.add(e.source);
      connected.add(e.target);
    }
    if (opts.focusId && validIds.has(opts.focusId)) connected.add(opts.focusId);
    const nodes = allNodes.filter((n) => connected.has(n.id));
    if (nodes.length > 0) return { nodes, edges: cleanEdges };
  }

  return { nodes: [...allNodes], edges: cleanEdges };
}

/** Builds a fresh Obsidian-style simulation, preserving existing node coordinates where available. */
export function createSimulation(
  inputNodes: readonly GraphInputNode[],
  inputEdges: readonly GraphInputEdge[],
  prevPositions?: Map<string, { x: number; y: number }>,
): GraphSimulation {
  const indexById = new Map<string, number>();
  const rawEdges: [number, number][] = [];
  const seenUndirected = new Set<string>();

  inputNodes.forEach((n, i) => indexById.set(n.id, i));

  const degree = new Int32Array(inputNodes.length);
  const neighbors = new Map<number, Set<number>>();

  for (const e of inputEdges) {
    const s = indexById.get(e.source);
    const t = indexById.get(e.target);
    if (s === undefined || t === undefined || s === t) continue;
    const key = s < t ? `${s}:${t}` : `${t}:${s}`;
    if (seenUndirected.has(key)) continue;
    seenUndirected.add(key);
    rawEdges.push([s, t]);
    degree[s]++;
    degree[t]++;
    if (!neighbors.has(s)) neighbors.set(s, new Set());
    if (!neighbors.has(t)) neighbors.set(t, new Set());
    neighbors.get(s)!.add(t);
    neighbors.get(t)!.add(s);
  }

  // Initial phyllotaxis placement at Obsidian's scale so the opening expansion looks lively and balanced.
  const golden = Math.PI * (3 - Math.sqrt(5));
  const spread = Math.max(45, Math.sqrt(inputNodes.length * 60 * 60 / Math.PI) * 0.35);
  const nodes: GraphNode[] = inputNodes.map((n, i) => {
    const deg = degree[i];
    const prev = prevPositions?.get(n.id);
    const r = 18 + Math.sqrt(i + 0.5) * Math.min(55, spread / Math.max(1, Math.sqrt(inputNodes.length) * 0.6));
    const angle = i * golden + ((hashStr(n.id) % 100) / 100) * 0.15;
    return {
      id: n.id,
      title: n.title,
      folder: n.folder,
      tags: n.tags,
      degree: deg,
      radius: Math.max(8, Math.min(Math.sqrt(deg + 1) * 3, 24)),
      x: prev ? prev.x : Math.cos(angle) * r,
      y: prev ? prev.y : Math.sin(angle) * r,
      vx: 0,
      vy: 0,
      fx: null,
      fy: null,
    };
  });

  const edges: GraphEdge[] = rawEdges.map(([s, t]) => {
    const ds = Math.max(1, degree[s]);
    const dt = Math.max(1, degree[t]);
    return {
      source: s,
      target: t,
      strength: OBSIDIAN_FORCES.linkStrength / Math.min(ds, dt),
      bias: ds / (ds + dt),
    };
  });

  return { nodes, edges, indexById, neighbors, alpha: 1, alphaTarget: 0 };
}

// Lightweight Barnes-Hut quadtree for O(N log N) many-body repulsion.
interface Quad {
  x0: number;
  y0: number;
  x1: number;
  y1: number;
  cx: number;
  cy: number;
  mass: number;
  leafIdx: number;
  children: (Quad | null)[] | null;
}

function buildQuadtree(nodes: readonly GraphNode[]): Quad | null {
  if (!nodes.length) return null;
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const n of nodes) {
    if (n.x < minX) minX = n.x;
    if (n.y < minY) minY = n.y;
    if (n.x > maxX) maxX = n.x;
    if (n.y > maxY) maxY = n.y;
  }
  const size = Math.max(maxX - minX, maxY - minY, 1) + 2;
  const root: Quad = {
    x0: minX - 1,
    y0: minY - 1,
    x1: minX - 1 + size,
    y1: minY - 1 + size,
    cx: 0,
    cy: 0,
    mass: 0,
    leafIdx: -1,
    children: null,
  };

  for (let i = 0; i < nodes.length; i++) {
    insertQuad(root, i, nodes, 0);
  }
  accumulateQuad(root, nodes);
  return root;
}

function insertQuad(q: Quad, idx: number, nodes: readonly GraphNode[], depth: number): void {
  if (depth > 18) {
    // Coincident nodes: accumulate directly into leaf
    q.mass += 1;
    return;
  }
  if (!q.children) {
    if (q.leafIdx === -1) {
      q.leafIdx = idx;
      return;
    }
    const existing = q.leafIdx;
    const ex = nodes[existing];
    const cur = nodes[idx];
    if (Math.abs(ex.x - cur.x) < 1e-4 && Math.abs(ex.y - cur.y) < 1e-4) {
      q.mass += 1;
      return;
    }
    q.leafIdx = -1;
    q.children = [null, null, null, null];
    insertChild(q, existing, nodes, depth + 1);
  }
  insertChild(q, idx, nodes, depth + 1);
}

function insertChild(q: Quad, idx: number, nodes: readonly GraphNode[], depth: number): void {
  const n = nodes[idx];
  const mx = (q.x0 + q.x1) * 0.5;
  const my = (q.y0 + q.y1) * 0.5;
  const right = n.x >= mx ? 1 : 0;
  const bottom = n.y >= my ? 1 : 0;
  const slot = (bottom << 1) | right;
  let child = q.children![slot];
  if (!child) {
    child = {
      x0: right ? mx : q.x0,
      y0: bottom ? my : q.y0,
      x1: right ? q.x1 : mx,
      y1: bottom ? q.y1 : my,
      cx: 0,
      cy: 0,
      mass: 0,
      leafIdx: -1,
      children: null,
    };
    q.children![slot] = child;
  }
  insertQuad(child, idx, nodes, depth);
}

function accumulateQuad(q: Quad, nodes: readonly GraphNode[]): void {
  if (!q.children) {
    if (q.leafIdx >= 0) {
      const n = nodes[q.leafIdx];
      q.cx = n.x;
      q.cy = n.y;
      q.mass += 1;
    }
    return;
  }
  let mass = 0;
  let wx = 0;
  let wy = 0;
  for (let i = 0; i < 4; i++) {
    const c = q.children[i];
    if (!c) continue;
    accumulateQuad(c, nodes);
    if (c.mass > 0) {
      mass += c.mass;
      wx += c.cx * c.mass;
      wy += c.cy * c.mass;
    }
  }
  q.mass = mass;
  if (mass > 0) {
    q.cx = wx / mass;
    q.cy = wy / mass;
  }
}

const jitter = makeJitter();

function applyManyBody(q: Quad, node: GraphNode, nodeIdx: number, alpha: number): void {
  if (q.mass <= 0) return;
  if (!q.children && q.leafIdx === nodeIdx && q.mass === 1) return;

  let dx = q.cx - node.x;
  let dy = q.cy - node.y;
  let distSq = dx * dx + dy * dy;
  const width = q.x1 - q.x0;

  if (!q.children || (width * width) / OBSIDIAN_FORCES.thetaSq < distSq) {
    if (dx === 0) {
      dx = jitter();
      distSq += dx * dx;
    }
    if (dy === 0) {
      dy = jitter();
      distSq += dy * dy;
    }
    if (distSq < OBSIDIAN_FORCES.repelDistanceMinSq) {
      distSq = Math.sqrt(OBSIDIAN_FORCES.repelDistanceMinSq * distSq);
    }
    const k = (OBSIDIAN_FORCES.repelStrength * q.mass * alpha) / distSq;
    node.vx += dx * k;
    node.vy += dy * k;
    return;
  }

  for (let i = 0; i < 4; i++) {
    const c = q.children[i];
    if (c) applyManyBody(c, node, nodeIdx, alpha);
  }
}

/** Runs one Obsidian physics step (60 Hz). Optional `ambientTime` (seconds) keeps a subtle living drift. */
export function stepSimulation(sim: GraphSimulation, ambientTime?: number): boolean {
  const { nodes, edges } = sim;
  const n = nodes.length;
  if (n === 0) {
    sim.alpha = 0;
    return false;
  }

  const target = ambientTime !== undefined ? Math.max(sim.alphaTarget, OBSIDIAN_FORCES.ambientAlpha) : sim.alphaTarget;
  // Alpha relaxation towards target (0 in static mode, 0.032 ambient breathing, 0.32 while dragging a node)
  sim.alpha += (target - sim.alpha) * OBSIDIAN_FORCES.alphaDecay;
  if (ambientTime === undefined && sim.alpha < OBSIDIAN_FORCES.alphaMin && sim.alphaTarget === 0) {
    sim.alpha = 0;
    return false;
  }

  const alpha = sim.alpha;

  // 1. Center force (forceX + forceY towards origin)
  const centerK = OBSIDIAN_FORCES.centerStrength * alpha;
  for (let i = 0; i < n; i++) {
    const node = nodes[i];
    node.vx += (0 - node.x) * centerK;
    node.vy += (0 - node.y) * centerK;
  }

  // 2. Link spring force (d3-force link with degree bias and predicted positions)
  const targetDist = OBSIDIAN_FORCES.linkDistance;
  for (let i = 0; i < edges.length; i++) {
    const e = edges[i];
    const s = nodes[e.source];
    const t = nodes[e.target];
    const dx = t.x + t.vx - s.x - s.vx || jitter();
    const dy = t.y + t.vy - s.y - s.vy || jitter();
    const dist = Math.sqrt(dx * dx + dy * dy);
    const l = ((dist - targetDist) / dist) * alpha * e.strength;
    const fx = dx * l;
    const fy = dy * l;
    t.vx -= fx * e.bias;
    t.vy -= fy * e.bias;
    s.vx += fx * (1 - e.bias);
    s.vy += fy * (1 - e.bias);
  }

  // 3. Many-body repulsion (Barnes-Hut quadtree)
  const tree = buildQuadtree(nodes);
  if (tree) {
    for (let i = 0; i < n; i++) {
      applyManyBody(tree, nodes[i], i, alpha);
    }
  }

  // 4. Node collision (radius 60, strength 0.5) so labels and nodes stay breathable
  const minSep = OBSIDIAN_FORCES.collideRadius * 2;
  const minSepSq = minSep * minSep;
  const colStr = OBSIDIAN_FORCES.collideStrength;
  for (let i = 0; i < n; i++) {
    const a = nodes[i];
    const ax = a.x + a.vx;
    const ay = a.y + a.vy;
    for (let j = i + 1; j < n; j++) {
      const b = nodes[j];
      let dx = ax - (b.x + b.vx);
      let dy = ay - (b.y + b.vy);
      let d2 = dx * dx + dy * dy;
      if (d2 >= minSepSq) continue;
      if (dx === 0) {
        dx = jitter();
        d2 += dx * dx;
      }
      if (dy === 0) {
        dy = jitter();
        d2 += dy * dy;
      }
      const d = Math.sqrt(d2);
      const push = ((minSep - d) / d) * colStr * 0.5;
      const px = dx * push;
      const py = dy * push;
      a.vx += px;
      a.vy += py;
      b.vx -= px;
      b.vy -= py;
    }
  }

  // 5. Optional subtle organic breathing impulse so nodes stay gently alive instead of freezing stiff
  if (ambientTime !== undefined) {
    const imp = OBSIDIAN_FORCES.ambientImpulse;
    for (let i = 0; i < n; i++) {
      const node = nodes[i];
      if (node.fx !== null || node.fy !== null) continue;
      const phase = i * 1.6180339 + (node.degree % 7) * 0.7;
      node.vx += Math.sin(ambientTime * 0.65 + phase) * imp;
      node.vy += Math.cos(ambientTime * 0.53 + phase * 1.3) * imp;
    }
  }

  // 6. Integrate with Obsidian velocity decay (0.6) and fixed-node pinning (fx/fy)
  const decay = OBSIDIAN_FORCES.velocityDecay;
  for (let i = 0; i < n; i++) {
    const node = nodes[i];
    if (node.fx === null) {
      node.vx *= decay;
      node.x += node.vx;
    } else {
      node.x = node.fx;
      node.vx = 0;
    }
    if (node.fy === null) {
      node.vy *= decay;
      node.y += node.vy;
    } else {
      node.y = node.fy;
      node.vy = 0;
    }
  }

  return ambientTime !== undefined || sim.alpha > OBSIDIAN_FORCES.alphaMin || sim.alphaTarget > 0;
}

/** Runs `ticks` synchronous layout iterations (used for reduced motion or testing). */
export function warmSimulation(sim: GraphSimulation, ticks = 120): void {
  for (let i = 0; i < ticks; i++) {
    if (!stepSimulation(sim)) break;
  }
}

/** Computes a camera framing every node cleanly inside a viewport of `width x height`. */
export function fitCamera(nodes: readonly GraphNode[], width: number, height: number, pad = 54): GraphCamera {
  if (!nodes.length || width <= 0 || height <= 0) return { x: 0, y: 0, scale: 0.6 };
  let minX = Infinity;
  let maxX = -Infinity;
  let minY = Infinity;
  let maxY = -Infinity;
  for (const n of nodes) {
    if (n.x - n.radius < minX) minX = n.x - n.radius;
    if (n.x + n.radius > maxX) maxX = n.x + n.radius;
    if (n.y - n.radius < minY) minY = n.y - n.radius;
    if (n.y + n.radius > maxY) maxY = n.y + n.radius;
  }
  const spanX = Math.max(240, maxX - minX);
  const spanY = Math.max(240, maxY - minY);
  const usableW = Math.max(60, width - pad * 2);
  const usableH = Math.max(60, height - pad * 2);
  const scale = Math.max(0.12, Math.min(1.4, Math.min(usableW / spanX, usableH / spanY)));
  return {
    x: (minX + maxX) / 2,
    y: (minY + maxY) / 2,
    scale,
  };
}

export function screenToWorld(sx: number, sy: number, width: number, height: number, cam: GraphCamera): { x: number; y: number } {
  return {
    x: (sx - width / 2) / cam.scale + cam.x,
    y: (sy - height / 2) / cam.scale + cam.y,
  };
}

export function worldToScreen(wx: number, wy: number, width: number, height: number, cam: GraphCamera): { x: number; y: number } {
  return {
    x: (wx - cam.x) * cam.scale + width / 2,
    y: (wy - cam.y) * cam.scale + height / 2,
  };
}

/** Obsidian's sub-linear visual node scale (`sqrt(1 / scale)`), keeping circles graceful at any zoom. */
export function visualNodeRadius(worldRadius: number, scale: number): number {
  const nodeScale = Math.sqrt(1 / Math.max(0.08, scale));
  return Math.max(3, worldRadius * nodeScale * scale);
}

/** Returns the index of the closest node under screen coordinates `(sx, sy)`, or `-1`. */
export function hitTestNode(
  nodes: readonly GraphNode[],
  sx: number,
  sy: number,
  width: number,
  height: number,
  cam: GraphCamera,
): number {
  let best = -1;
  let bestDistSq = Infinity;
  for (let i = 0; i < nodes.length; i++) {
    const n = nodes[i];
    const p = worldToScreen(n.x, n.y, width, height, cam);
    const visR = visualNodeRadius(n.radius, cam.scale);
    const hitR = Math.max(visR + 5, 11);
    const dx = p.x - sx;
    const dy = p.y - sy;
    const d2 = dx * dx + dy * dy;
    if (d2 <= hitR * hitR && d2 < bestDistSq) {
      bestDistSq = d2;
      best = i;
    }
  }
  return best;
}

/** Smoothly interpolates `cam` one frame towards `targetScale` while keeping screen anchor `(anchorX, anchorY)` fixed. */
export function stepSmoothZoom(
  cam: GraphCamera,
  targetScale: number,
  anchorX: number,
  anchorY: number,
  width: number,
  height: number,
  damping = 0.82,
): { cam: GraphCamera; moving: boolean } {
  const clampedTarget = Math.max(0.08, Math.min(6, targetScale));
  const ratio = cam.scale > clampedTarget ? cam.scale / clampedTarget : clampedTarget / cam.scale;
  if (ratio - 1 < 0.002) {
    if (cam.scale === clampedTarget) return { cam, moving: false };
    const before = screenToWorld(anchorX, anchorY, width, height, cam);
    return {
      cam: {
        scale: clampedTarget,
        x: before.x - (anchorX - width / 2) / clampedTarget,
        y: before.y - (anchorY - height / 2) / clampedTarget,
      },
      moving: false,
    };
  }
  const before = screenToWorld(anchorX, anchorY, width, height, cam);
  const nextScale = cam.scale * damping + clampedTarget * (1 - damping);
  return {
    cam: {
      scale: nextScale,
      x: before.x - (anchorX - width / 2) / nextScale,
      y: before.y - (anchorY - height / 2) / nextScale,
    },
    moving: true,
  };
}
