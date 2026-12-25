import { useEffect, useMemo, useRef, useState } from "react";
import { useReducedMotion } from "motion/react";
import { ArrowSquareOut, Crosshair, Eye, MagnifyingGlass, Plus, X } from "../../ui/iconset";
import { Segmented } from "../../ui/controls";
import { t } from "../../i18n";
import type { ObsidianGraphEdge, ObsidianNoteMeta } from "../../platform/obsidian";
import {
  OBSIDIAN_FORCES,
  createSimulation,
  filterGraphScope,
  fitCamera,
  hitTestNode,
  screenToWorld,
  stepSimulation,
  stepSmoothZoom,
  visualNodeRadius,
  warmSimulation,
  worldToScreen,
  type GraphCamera,
  type GraphSimulation,
} from "./graph";

interface Props {
  notes: ObsidianNoteMeta[];
  edges: ObsidianGraphEdge[];
  activeNotePath: string | null;
  scope: "global" | "local";
  showOrphans: boolean;
  onScopeChange: (scope: "global" | "local") => void;
  onToggleOrphans: () => void;
  onSelectNote: (path: string | null) => void;
  onOpenNote: (path: string) => void;
  onOpenInObsidian: (path: string) => void;
}

interface Palette {
  accent: string;
  purple: string;
  label: string;
  label2: string;
  label3: string;
  edge: string;
  nodeFill: string;
  surface: string;
}

function readPalette(el: HTMLElement): Palette {
  const cs = getComputedStyle(el);
  const pick = (name: string, fallback: string) => cs.getPropertyValue(name).trim() || fallback;
  return {
    accent: pick("--color-accent", "#3b82f6"),
    purple: pick("--color-purple", "#a855f7"),
    label: pick("--color-label", "#ffffff"),
    label2: pick("--color-label-2", "rgba(255,255,255,0.78)"),
    label3: pick("--color-label-3", "rgba(255,255,255,0.45)"),
    edge: pick("--color-fill-3", "rgba(255,255,255,0.16)"),
    nodeFill: pick("--color-label-2", "rgba(255,255,255,0.68)"),
    surface: pick("--color-surface", "#161618"),
  };
}

interface Rect {
  x0: number;
  y0: number;
  x1: number;
  y1: number;
}

function overlapsAny(r: Rect, placed: readonly Rect[]): boolean {
  for (let i = 0; i < placed.length; i++) {
    const o = placed[i];
    if (r.x0 < o.x1 && r.x1 > o.x0 && r.y0 < o.y1 && r.y1 > o.y0) return true;
  }
  return false;
}

export function GraphCanvas({
  notes,
  edges,
  activeNotePath,
  scope,
  showOrphans,
  onScopeChange,
  onToggleOrphans,
  onSelectNote,
  onOpenNote,
  onOpenInObsidian,
}: Props) {
  const reduced = useReducedMotion() ?? false;
  const wrapRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const simRef = useRef<GraphSimulation | null>(null);
  const camRef = useRef<GraphCamera>({ x: 0, y: 0, scale: 0.65 });
  const zoomRef = useRef({ targetScale: 0.65, anchorX: 300, anchorY: 180 });
  const panVelRef = useRef({ vx: 0, vy: 0, lastX: 0, lastY: 0, lastAt: 0 });
  const sizeRef = useRef({ w: 600, h: 360 });
  const hoverRef = useRef<number>(-1);
  // Smooth per-frame highlight fade (matches Obsidian's `bo(cur, target, 0.85)`).
  const hoverFadeRef = useRef(0);
  // Active pointers for 2-finger touch pinch-to-zoom.
  const pointersRef = useRef<Map<number, { x: number; y: number }>>(new Map());
  const pinchRef = useRef<{ dist: number; midX: number; midY: number } | null>(null);
  const dragRef = useRef<{
    kind: "pan" | "node";
    pointerId: number;
    nodeIdx: number;
    startX: number;
    startY: number;
    camStartX: number;
    camStartY: number;
    moved: boolean;
  } | null>(null);
  const rafRef = useRef<number | null>(null);
  const positionsCacheRef = useRef<Map<string, { x: number; y: number }>>(new Map());
  const redrawRef = useRef<() => void>(() => {});
  const kickLoopRef = useRef<() => void>(() => {});

  const [query, setQuery] = useState("");
  const [hoveredId, setHoveredId] = useState<string | null>(null);
  const [selectedId, setSelectedId] = useState<string | null>(activeNotePath);
  // Keep local-graph anchor even when the user clicks empty space to clear node selection.
  const localAnchorRef = useRef<string | null>(activeNotePath);
  const selectedIdRef = useRef<string | null>(activeNotePath);
  const matchedIdsRef = useRef<Set<string> | null>(null);
  const lastTopologyKeyRef = useRef<string>("");

  useEffect(() => {
    setSelectedId(activeNotePath);
    if (activeNotePath) localAnchorRef.current = activeNotePath;
  }, [activeNotePath]);

  selectedIdRef.current = selectedId;
  if (selectedId) localAnchorRef.current = selectedId;

  const localFocus = selectedId ?? localAnchorRef.current ?? activeNotePath;
  const effectiveScope: "global" | "local" = scope === "local" && localFocus ? "local" : "global";
  // Only depend on focusId when it can actually change which nodes appear in the graph.
  const scopeFocusId = effectiveScope === "local" || !showOrphans ? localFocus : null;

  const filtered = useMemo(() => {
    const inputNodes = notes.map((n) => ({ id: n.path, title: n.title, folder: n.folder, tags: n.tags }));
    return filterGraphScope(inputNodes, edges, {
      scope: effectiveScope,
      focusId: scopeFocusId,
      showOrphans,
      depth: 1,
    });
  }, [notes, edges, effectiveScope, scopeFocusId, showOrphans]);

  const topologyKey = useMemo(() => {
    const nKey = filtered.nodes.map((n) => n.id).join("\0");
    const eKey = filtered.edges.map((e) => `${e.source}>${e.target}`).join("\0");
    return `${nKey}||${eKey}`;
  }, [filtered]);

  const matchedIds = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return null;
    const words = q.split(/\s+/).filter(Boolean);
    const set = new Set<string>();
    for (const n of filtered.nodes) {
      const hay = `${n.title} ${n.folder} ${n.tags.join(" ")}`.toLowerCase();
      if (words.every((w) => hay.includes(w))) set.add(n.id);
    }
    return set;
  }, [filtered.nodes, query]);

  matchedIdsRef.current = matchedIds;

  const noteByPath = useMemo(() => new Map(notes.map((n) => [n.path, n])), [notes]);

  const drawFrame = () => {
    const canvas = canvasRef.current;
    const sim = simRef.current;
    if (!canvas || !sim) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    const { w, h } = sizeRef.current;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    if (canvas.width !== Math.round(w * dpr) || canvas.height !== Math.round(h * dpr)) {
      canvas.width = Math.round(w * dpr);
      canvas.height = Math.round(h * dpr);
    }

    const pal = readPalette(canvas);
    const cam = camRef.current;
    const dragNodeIdx = dragRef.current?.kind === "node" && dragRef.current.moved ? dragRef.current.nodeIdx : -1;
    const hov = dragNodeIdx >= 0 ? dragNodeIdx : hoverRef.current;
    const curSelectedId = selectedIdRef.current;
    const curMatchedIds = matchedIdsRef.current;
    const selIdx = curSelectedId ? (sim.indexById.get(curSelectedId) ?? -1) : -1;
    const focusIdx = hov >= 0 ? hov : selIdx;
    const focusNeighbors = focusIdx >= 0 ? sim.neighbors.get(focusIdx) : undefined;
    const hoverBlend = hoverFadeRef.current;

    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, w, h);

    // Subtle spatial dot grid that fades smoothly as zoom changes
    if (cam.scale >= 0.35) {
      const step = 64 * cam.scale;
      if (step >= 18) {
        const offX = ((-cam.x * cam.scale + w / 2) % step + step) % step;
        const offY = ((-cam.y * cam.scale + h / 2) % step + step) % step;
        ctx.fillStyle = pal.edge;
        ctx.globalAlpha = Math.min(0.24, (cam.scale - 0.35) * 0.45);
        for (let gx = offX; gx < w; gx += step) {
          for (let gy = offY; gy < h; gy += step) {
            ctx.fillRect(gx, gy, 1, 1);
          }
        }
        ctx.globalAlpha = 1;
      }
    }

    // 1. Edges (dimmed edges first, highlighted edges on top)
    const activeEdges: number[] = [];
    for (let i = 0; i < sim.edges.length; i++) {
      const e = sim.edges[i];
      const touchedFocus = focusIdx >= 0 && (e.source === focusIdx || e.target === focusIdx);
      if (touchedFocus) {
        activeEdges.push(i);
        continue;
      }
      const a = sim.nodes[e.source];
      const b = sim.nodes[e.target];
      const pa = worldToScreen(a.x, a.y, w, h, cam);
      const pb = worldToScreen(b.x, b.y, w, h, cam);
      const touchedMatch = curMatchedIds !== null && (curMatchedIds.has(a.id) || curMatchedIds.has(b.id));

      ctx.beginPath();
      ctx.moveTo(pa.x, pa.y);
      ctx.lineTo(pb.x, pb.y);
      if (curMatchedIds !== null) {
        ctx.strokeStyle = touchedMatch ? pal.accent : pal.edge;
        ctx.globalAlpha = touchedMatch ? 0.48 : 0.07;
        ctx.lineWidth = 1;
      } else {
        ctx.strokeStyle = pal.edge;
        ctx.globalAlpha = 0.42 * (1 - hoverBlend * 0.72);
        ctx.lineWidth = 1;
      }
      ctx.stroke();
    }

    for (let k = 0; k < activeEdges.length; k++) {
      const e = sim.edges[activeEdges[k]];
      const a = sim.nodes[e.source];
      const b = sim.nodes[e.target];
      const pa = worldToScreen(a.x, a.y, w, h, cam);
      const pb = worldToScreen(b.x, b.y, w, h, cam);
      ctx.beginPath();
      ctx.moveTo(pa.x, pa.y);
      ctx.lineTo(pb.x, pb.y);
      ctx.strokeStyle = pal.purple;
      ctx.globalAlpha = hov >= 0 ? 0.72 : 0.52;
      ctx.lineWidth = Math.max(1.1, Math.min(2, 1.3 * Math.sqrt(cam.scale)));
      ctx.stroke();
    }

    ctx.globalAlpha = 1;

    // 2. Nodes (Obsidian `sqrt(1 / scale)` sizing keeps dots refined instead of bloated)
    const screenPts: { x: number; y: number; r: number }[] = new Array(sim.nodes.length);
    for (let i = 0; i < sim.nodes.length; i++) {
      const node = sim.nodes[i];
      const p = worldToScreen(node.x, node.y, w, h, cam);
      const r = visualNodeRadius(node.radius, cam.scale);
      screenPts[i] = { x: p.x, y: p.y, r };
      if (p.x < -40 || p.x > w + 40 || p.y < -40 || p.y > h + 40) continue;

      const isHov = i === hov;
      const isSel = i === selIdx;
      const isNeighbor = Boolean(focusNeighbors?.has(i));
      const isMatch = curMatchedIds === null || curMatchedIds.has(node.id);
      const hoverDim = hov >= 0 && !isHov && !isNeighbor;
      const searchDim = curMatchedIds !== null && !isMatch;

      if (isSel || isHov) {
        ctx.beginPath();
        ctx.arc(p.x, p.y, r + 4, 0, Math.PI * 2);
        ctx.fillStyle = pal.purple;
        ctx.globalAlpha = isHov ? 0.28 : 0.2;
        ctx.fill();
      }

      ctx.beginPath();
      ctx.arc(p.x, p.y, r, 0, Math.PI * 2);
      ctx.fillStyle = isSel || isHov ? pal.purple : isNeighbor && hov >= 0 ? pal.accent : curMatchedIds !== null && isMatch ? pal.accent : pal.nodeFill;
      const baseAlpha = isSel || isHov ? 1 : isNeighbor ? 0.92 : 0.82;
      ctx.globalAlpha = searchDim ? 0.14 : hoverDim ? baseAlpha * (1 - hoverBlend * 0.78) : baseAlpha;
      ctx.fill();
    }

    // 3. Labels with Obsidian zoom-fade (`log2(scale)`) + priority collision avoidance so titles never overlap
    const textFade = Math.max(0, Math.min(1, Math.log2(Math.max(0.1, cam.scale)) + 1.45));
    const labelCandidates: { idx: number; priority: number; alpha: number; bold: boolean }[] = [];
    for (let i = 0; i < sim.nodes.length; i++) {
      const p = screenPts[i];
      if (p.x < -20 || p.x > w + 20 || p.y < -20 || p.y > h + 20) continue;
      const node = sim.nodes[i];
      const isHov = i === hov;
      const isSel = i === selIdx;
      const isNeighbor = Boolean(focusNeighbors?.has(i));
      const isMatch = curMatchedIds !== null && curMatchedIds.has(node.id);

      if (isHov) {
        labelCandidates.push({ idx: i, priority: 1000, alpha: 1, bold: true });
      } else if (isSel) {
        labelCandidates.push({ idx: i, priority: 900, alpha: 1, bold: true });
      } else if (isMatch) {
        labelCandidates.push({ idx: i, priority: 800 + node.degree, alpha: 0.95, bold: false });
      } else if (hov >= 0 && isNeighbor) {
        labelCandidates.push({ idx: i, priority: 700 + node.degree, alpha: 0.9, bold: false });
      } else if (curMatchedIds === null && textFade > 0.04) {
        const hoverPenalty = hov >= 0 ? 1 - hoverBlend * 0.8 : 1;
        const alpha = textFade * 0.82 * hoverPenalty;
        if (alpha > 0.05) {
          labelCandidates.push({ idx: i, priority: (isNeighbor ? 300 : 100) + node.degree, alpha, bold: false });
        }
      }
    }

    labelCandidates.sort((a, b) => b.priority - a.priority);
    const placedLabels: Rect[] = [];

    for (let c = 0; c < labelCandidates.length; c++) {
      const item = labelCandidates[c];
      const node = sim.nodes[item.idx];
      const p = screenPts[item.idx];
      const fontSize = item.bold ? 11.5 : 10.5;
      ctx.font = `${item.bold ? "600" : "500"} ${fontSize}px Inter Variable, system-ui, sans-serif`;
      const labelText = node.title.length > 26 ? `${node.title.slice(0, 25)}…` : node.title;
      const tw = ctx.measureText(labelText).width;
      const ty = p.y + p.r + 5;
      const box: Rect = {
        x0: p.x - tw / 2 - 4,
        y0: ty - 2,
        x1: p.x + tw / 2 + 4,
        y1: ty + fontSize + 3,
      };
      // Always draw hovered/selected; skip lower-priority labels that would overlap an already placed label.
      if (item.priority < 900 && overlapsAny(box, placedLabels)) continue;
      placedLabels.push(box);

      ctx.textAlign = "center";
      ctx.textBaseline = "top";
      if (item.bold) {
        ctx.globalAlpha = 0.88;
        ctx.fillStyle = pal.surface;
        ctx.beginPath();
        ctx.roundRect(box.x0 - 1, box.y0, box.x1 - box.x0 + 2, box.y1 - box.y0 + 1, 5);
        ctx.fill();
        ctx.globalAlpha = 1;
        ctx.fillStyle = pal.label;
      } else {
        ctx.globalAlpha = item.alpha;
        ctx.fillStyle = pal.label2;
      }
      ctx.fillText(labelText, p.x, ty);
    }

    ctx.globalAlpha = 1;
  };

  redrawRef.current = drawFrame;

  const kickLoop = () => {
    if (rafRef.current !== null) return;
    const tick = () => {
      rafRef.current = null;
      const sim = simRef.current;
      if (!sim) return;

      let active = false;

      // 1. Live Obsidian force simulation tick (continuous gentle drift while visible; static under reduced-motion)
      if (!reduced && !document.hidden) {
        if (stepSimulation(sim, performance.now() * 0.001)) active = true;
      }

      // 2. Smooth zoom interpolation towards targetScale (anchored at cursor or pinch center)
      const z = zoomRef.current;
      if (reduced) {
        if (camRef.current.scale !== z.targetScale) {
          camRef.current = stepSmoothZoom(camRef.current, z.targetScale, z.anchorX, z.anchorY, sizeRef.current.w, sizeRef.current.h, 0).cam;
        }
      } else {
        const res = stepSmoothZoom(camRef.current, z.targetScale, z.anchorX, z.anchorY, sizeRef.current.w, sizeRef.current.h, 0.82);
        camRef.current = res.cam;
        if (res.moving) active = true;
      }

      // 3. Smooth pan inertia after dragging canvas (matches Obsidian's 0.9 decay)
      const pv = panVelRef.current;
      if (!dragRef.current && !pinchRef.current && (Math.abs(pv.vx) > 0.08 || Math.abs(pv.vy) > 0.08)) {
        camRef.current = {
          ...camRef.current,
          x: camRef.current.x - pv.vx / camRef.current.scale,
          y: camRef.current.y - pv.vy / camRef.current.scale,
        };
        pv.vx *= 0.88;
        pv.vy *= 0.88;
        active = true;
      } else if (!dragRef.current) {
        pv.vx = 0;
        pv.vy = 0;
      }

      // 4. Smooth hover highlight fade (matches Obsidian `bo(a, b, 0.85)`)
      const targetHover = hoverRef.current >= 0 || dragRef.current?.kind === "node" ? 1 : 0;
      if (reduced) {
        hoverFadeRef.current = targetHover;
      } else if (Math.abs(hoverFadeRef.current - targetHover) > 0.01) {
        hoverFadeRef.current = hoverFadeRef.current * 0.82 + targetHover * 0.18;
        active = true;
      } else {
        hoverFadeRef.current = targetHover;
      }

      redrawRef.current();
      if (active) {
        rafRef.current = requestAnimationFrame(tick);
      }
    };
    rafRef.current = requestAnimationFrame(tick);
  };

  kickLoopRef.current = kickLoop;

  // Pause rAF when document is hidden and resume cleanly when visible again; stop on unmount.
  useEffect(() => {
    const onVis = () => {
      if (!document.hidden && !reduced) kickLoopRef.current();
    };
    document.addEventListener("visibilitychange", onVis);
    return () => {
      document.removeEventListener("visibilitychange", onVis);
      if (rafRef.current !== null) {
        cancelAnimationFrame(rafRef.current);
        rafRef.current = null;
      }
    };
  }, [reduced]);

  // Rebuild simulation ONLY when the actual set of graph nodes/edges or reduced-motion changes.
  useEffect(() => {
    const key = `${topologyKey}::${reduced ? "1" : "0"}`;
    if (key === lastTopologyKeyRef.current && simRef.current) return;
    lastTopologyKeyRef.current = key;

    if (simRef.current) {
      for (const n of simRef.current.nodes) {
        positionsCacheRef.current.set(n.id, { x: n.x, y: n.y });
      }
    }
    // Measure equilibrium bounds on a scratch copy so the camera frames the settled graph accurately,
    // while the real simulation plays its full live Obsidian opening motion from alpha = 1.
    const probe = createSimulation(filtered.nodes, filtered.edges, positionsCacheRef.current);
    warmSimulation(probe, 140);
    const fitted = fitCamera(probe.nodes, sizeRef.current.w, sizeRef.current.h);

    const sim = createSimulation(filtered.nodes, filtered.edges, positionsCacheRef.current);
    if (reduced) {
      warmSimulation(sim, 140);
      sim.alpha = 0;
    } else {
      warmSimulation(sim, 8);
      sim.alpha = 0.95;
    }
    simRef.current = sim;
    camRef.current = fitted;
    zoomRef.current = { targetScale: fitted.scale, anchorX: sizeRef.current.w / 2, anchorY: sizeRef.current.h / 2 };
    kickLoopRef.current();
  }, [topologyKey, filtered, reduced]);

  // Redraw when highlight state changes without resetting simulation or interrupting animation.
  useEffect(() => {
    redrawRef.current();
  }, [selectedId, matchedIds]);

  // Non-passive native wheel + macOS gesture listeners for smooth mouse zoom AND trackpad pinch-to-zoom.
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const onNativeWheel = (e: WheelEvent) => {
      e.preventDefault();
      e.stopPropagation();
      const rect = canvas.getBoundingClientRect();
      const sx = e.clientX - rect.left;
      const sy = e.clientY - rect.top;
      let dy = e.deltaY;
      if (e.deltaMode === 1) dy *= 40;
      else if (e.deltaMode === 2) dy *= 800;
      dy = Math.max(-180, Math.min(180, dy));

      // Precision touchpad pinch sends wheel with ctrlKey=true and continuous fine deltaY;
      // mouse wheel uses Obsidian's exponential curve 1.5^(-dy/120).
      const factor = e.ctrlKey ? Math.exp(-dy * 0.014) : Math.pow(1.5, -dy / 120);
      const nextTarget = Math.max(0.08, Math.min(6, zoomRef.current.targetScale * factor));
      zoomRef.current = {
        targetScale: nextTarget,
        anchorX: sx,
        anchorY: sy,
      };
      kickLoopRef.current();
    };

    // macOS WebKit trackpad pinch fires non-standard gesturestart/gesturechange events.
    let gestureBase = 1;
    const onGestureStart = (e: Event) => {
      e.preventDefault();
      gestureBase = zoomRef.current.targetScale;
    };
    const onGestureChange = (e: Event) => {
      e.preventDefault();
      const ge = e as Event & { scale?: number; clientX?: number; clientY?: number };
      if (typeof ge.scale !== "number" || !Number.isFinite(ge.scale)) return;
      const rect = canvas.getBoundingClientRect();
      const sx = typeof ge.clientX === "number" ? ge.clientX - rect.left : sizeRef.current.w / 2;
      const sy = typeof ge.clientY === "number" ? ge.clientY - rect.top : sizeRef.current.h / 2;
      zoomRef.current = {
        targetScale: Math.max(0.08, Math.min(6, gestureBase * ge.scale)),
        anchorX: sx,
        anchorY: sy,
      };
      kickLoopRef.current();
    };

    canvas.addEventListener("wheel", onNativeWheel, { passive: false });
    canvas.addEventListener("gesturestart", onGestureStart, { passive: false });
    canvas.addEventListener("gesturechange", onGestureChange, { passive: false });
    return () => {
      canvas.removeEventListener("wheel", onNativeWheel);
      canvas.removeEventListener("gesturestart", onGestureStart);
      canvas.removeEventListener("gesturechange", onGestureChange);
    };
  }, []);

  // Follow container resize smoothly.
  useEffect(() => {
    const el = wrapRef.current;
    if (!el) return;
    const update = () => {
      const rect = el.getBoundingClientRect();
      if (rect.width > 0 && rect.height > 0) {
        sizeRef.current = { w: rect.width, h: rect.height };
        redrawRef.current();
      }
    };
    update();
    const ro = new ResizeObserver(update);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const zoomBy = (factor: number, cx?: number, cy?: number) => {
    const { w, h } = sizeRef.current;
    const nextTarget = Math.max(0.08, Math.min(6, zoomRef.current.targetScale * factor));
    zoomRef.current = {
      targetScale: nextTarget,
      anchorX: cx ?? w / 2,
      anchorY: cy ?? h / 2,
    };
    kickLoop();
  };

  const resetView = () => {
    if (!simRef.current) return;
    const fitted = fitCamera(simRef.current.nodes, sizeRef.current.w, sizeRef.current.h);
    camRef.current = { x: fitted.x, y: fitted.y, scale: camRef.current.scale };
    zoomRef.current = { targetScale: fitted.scale, anchorX: sizeRef.current.w / 2, anchorY: sizeRef.current.h / 2 };
    panVelRef.current.vx = 0;
    panVelRef.current.vy = 0;
    kickLoop();
  };

  const localPoint = (e: React.PointerEvent<HTMLCanvasElement>) => {
    const rect = e.currentTarget.getBoundingClientRect();
    return { x: e.clientX - rect.left, y: e.clientY - rect.top };
  };

  const computePinch = () => {
    const pts = [...pointersRef.current.values()];
    if (pts.length < 2) return null;
    const [a, b] = pts;
    return {
      dist: Math.max(1, Math.hypot(b.x - a.x, b.y - a.y)),
      midX: (a.x + b.x) / 2,
      midY: (a.y + b.y) / 2,
    };
  };

  const onPointerDown = (e: React.PointerEvent<HTMLCanvasElement>) => {
    if (e.button !== 0 || !simRef.current) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    const pt = localPoint(e);
    pointersRef.current.set(e.pointerId, pt);

    // 2-finger touch pinch starts: cancel any single-pointer drag cleanly
    if (pointersRef.current.size >= 2) {
      if (dragRef.current?.kind === "node") {
        const prevNode = simRef.current.nodes[dragRef.current.nodeIdx];
        if (prevNode) {
          prevNode.fx = null;
          prevNode.fy = null;
        }
        simRef.current.alphaTarget = 0;
      }
      dragRef.current = null;
      panVelRef.current.vx = 0;
      panVelRef.current.vy = 0;
      pinchRef.current = computePinch();
      return;
    }

    panVelRef.current = { vx: 0, vy: 0, lastX: pt.x, lastY: pt.y, lastAt: performance.now() };
    const hit = hitTestNode(simRef.current.nodes, pt.x, pt.y, sizeRef.current.w, sizeRef.current.h, camRef.current);
    if (hit >= 0) {
      // Do not pin node.fx/fy until the pointer actually drags, so simple clicks never freeze live motion.
      dragRef.current = {
        kind: "node",
        pointerId: e.pointerId,
        nodeIdx: hit,
        startX: pt.x,
        startY: pt.y,
        camStartX: camRef.current.x,
        camStartY: camRef.current.y,
        moved: false,
      };
      kickLoopRef.current();
    } else {
      dragRef.current = {
        kind: "pan",
        pointerId: e.pointerId,
        nodeIdx: -1,
        startX: pt.x,
        startY: pt.y,
        camStartX: camRef.current.x,
        camStartY: camRef.current.y,
        moved: false,
      };
    }
  };

  const onPointerMove = (e: React.PointerEvent<HTMLCanvasElement>) => {
    const sim = simRef.current;
    if (!sim) return;
    const pt = localPoint(e);

    if (pointersRef.current.has(e.pointerId)) {
      pointersRef.current.set(e.pointerId, pt);
    }

    // Active 2-finger touch pinch-to-zoom + midpoint pan
    if (pointersRef.current.size >= 2) {
      const nextPinch = computePinch();
      const prevPinch = pinchRef.current;
      if (nextPinch && prevPinch) {
        const ratio = nextPinch.dist / prevPinch.dist;
        const panDx = nextPinch.midX - prevPinch.midX;
        const panDy = nextPinch.midY - prevPinch.midY;
        camRef.current = {
          ...camRef.current,
          x: camRef.current.x - panDx / camRef.current.scale,
          y: camRef.current.y - panDy / camRef.current.scale,
        };
        zoomRef.current = {
          targetScale: Math.max(0.08, Math.min(6, zoomRef.current.targetScale * ratio)),
          anchorX: nextPinch.midX,
          anchorY: nextPinch.midY,
        };
        pinchRef.current = nextPinch;
        kickLoop();
      }
      return;
    }

    const drag = dragRef.current;
    if (drag && drag.pointerId === e.pointerId) {
      const dx = pt.x - drag.startX;
      const dy = pt.y - drag.startY;
      if (dx * dx + dy * dy > 25) drag.moved = true;

      if (drag.kind === "node") {
        if (drag.moved) {
          const world = screenToWorld(pt.x, pt.y, sizeRef.current.w, sizeRef.current.h, camRef.current);
          const node = sim.nodes[drag.nodeIdx];
          if (node) {
            node.fx = world.x;
            node.fy = world.y;
            // Exact Obsidian drag behaviour: keep simulation alive at alphaTarget = 0.3 so neighbors stretch elastically!
            sim.alpha = Math.max(sim.alpha, OBSIDIAN_FORCES.dragAlphaTarget);
            sim.alphaTarget = OBSIDIAN_FORCES.dragAlphaTarget;
          }
          kickLoopRef.current();
        }
      } else {
        const now = performance.now();
        const pv = panVelRef.current;
        const stepDx = pt.x - pv.lastX;
        const stepDy = pt.y - pv.lastY;
        pv.vx = pv.vx * 0.65 + stepDx * 0.35;
        pv.vy = pv.vy * 0.65 + stepDy * 0.35;
        pv.lastX = pt.x;
        pv.lastY = pt.y;
        pv.lastAt = now;
        camRef.current = {
          ...camRef.current,
          x: drag.camStartX - dx / camRef.current.scale,
          y: drag.camStartY - dy / camRef.current.scale,
        };
        // Keep the rAF loop alive so pan never stalls ongoing physics or smooth zoom.
        kickLoopRef.current();
      }
      return;
    }

    const hit = hitTestNode(sim.nodes, pt.x, pt.y, sizeRef.current.w, sizeRef.current.h, camRef.current);
    if (hit !== hoverRef.current) {
      hoverRef.current = hit;
      setHoveredId(hit >= 0 ? sim.nodes[hit].id : null);
      kickLoop();
    }
  };

  const releasePointer = (e: React.PointerEvent<HTMLCanvasElement>) => {
    const sim = simRef.current;
    pointersRef.current.delete(e.pointerId);
    if (pointersRef.current.size < 2) {
      pinchRef.current = null;
    }
    if (e.currentTarget.hasPointerCapture(e.pointerId)) {
      e.currentTarget.releasePointerCapture(e.pointerId);
    }
    const drag = dragRef.current;
    if (!drag || drag.pointerId !== e.pointerId) return;
    dragRef.current = null;
    if (!sim) return;

    if (drag.kind === "node") {
      const node = sim.nodes[drag.nodeIdx];
      if (node) {
        node.fx = null;
        node.fy = null;
        sim.alphaTarget = 0;
        if (drag.moved) {
          sim.alpha = Math.max(sim.alpha, OBSIDIAN_FORCES.dragAlphaTarget);
        } else {
          selectedIdRef.current = node.id;
          setSelectedId(node.id);
          onSelectNote(node.id);
        }
      }
      kickLoopRef.current();
    } else {
      if (!drag.moved) {
        // Single click on empty canvas clears the previous node selection.
        selectedIdRef.current = null;
        setSelectedId(null);
        onSelectNote(null);
        panVelRef.current.vx = 0;
        panVelRef.current.vy = 0;
      } else if (performance.now() - panVelRef.current.lastAt > 80) {
        // Keep gentle pan inertia only if pointer was still moving right before release.
        panVelRef.current.vx = 0;
        panVelRef.current.vy = 0;
      }
      kickLoopRef.current();
    }
  };

  const onDoubleClick = (e: React.MouseEvent<HTMLCanvasElement>) => {
    const sim = simRef.current;
    if (!sim) return;
    const rect = e.currentTarget.getBoundingClientRect();
    const hit = hitTestNode(sim.nodes, e.clientX - rect.left, e.clientY - rect.top, sizeRef.current.w, sizeRef.current.h, camRef.current);
    if (hit >= 0) {
      onOpenNote(sim.nodes[hit].id);
    }
  };

  const selectedMeta = selectedId ? noteByPath.get(selectedId) ?? null : null;

  return (
    <div ref={wrapRef} data-wheel className="relative min-h-0 flex-1 overflow-hidden rounded-[12px] bg-fill-1">
      <canvas
        ref={canvasRef}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={releasePointer}
        onPointerCancel={releasePointer}
        onPointerLeave={() => {
          if (!dragRef.current && hoverRef.current !== -1) {
            hoverRef.current = -1;
            setHoveredId(null);
            kickLoop();
          }
        }}
        onDoubleClick={onDoubleClick}
        className={`block h-full w-full touch-none select-none ${hoveredId ? "cursor-pointer" : "cursor-grab active:cursor-grabbing"}`}
      />

      {/* Top-left floating filter & scope controls */}
      <div className="pointer-events-none absolute top-2 left-2 right-2 flex items-center justify-between gap-2">
        <div className="pointer-events-auto flex items-center gap-1.5">
          <div className="flex h-6 items-center gap-1.5 rounded-full bg-surface/85 px-2.5 shadow-sm ring-1 ring-fill-3 backdrop-blur-md">
            <MagnifyingGlass size={12} weight="bold" className="shrink-0 text-label-3" />
            <input
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Escape") {
                  e.stopPropagation();
                  setQuery("");
                  e.currentTarget.blur();
                }
              }}
              placeholder={t("Im Graph filtern…")}
              className="w-28 bg-transparent text-caption text-label outline-none placeholder:text-label-4"
            />
            {query && (
              <button
                aria-label={t("Filter leeren")}
                onClick={() => setQuery("")}
                className="text-label-3 hover:text-label"
              >
                <X size={11} weight="bold" />
              </button>
            )}
          </div>

          <div className="rounded-full bg-surface/85 shadow-sm ring-1 ring-fill-3 backdrop-blur-md">
            <Segmented
              id="obsidian-graph-scope"
              size="sm"
              label={t("Graph-Bereich")}
              value={effectiveScope}
              onChange={onScopeChange}
              options={[
                { value: "global", label: t("Alle") },
                { value: "local", label: t("Lokal") },
              ]}
            />
          </div>

          {effectiveScope === "global" && (
            <button
              onClick={onToggleOrphans}
              className={`h-6 rounded-full px-2.5 text-caption font-medium shadow-sm ring-1 ring-fill-3 backdrop-blur-md transition-colors ${
                showOrphans
                  ? "bg-secondary-container text-on-secondary-container"
                  : "bg-surface/85 text-label-3 hover:text-label-2"
              }`}
            >
              {t("Ohne Links")}
            </button>
          )}
        </div>

        <span className="pointer-events-auto rounded-full bg-surface/80 px-2 py-0.5 text-[11px] tabular-nums text-label-3 ring-1 ring-fill-3 backdrop-blur-md">
          {t("{notes} Notizen · {links} Links", { notes: filtered.nodes.length, links: filtered.edges.length })}
        </span>
      </div>

      {/* Bottom-left selected node preview card */}
      {selectedMeta && (
        <div className="absolute bottom-2 left-2 flex max-w-[330px] items-center gap-2 rounded-[10px] bg-surface/92 px-2.5 py-1.5 shadow-md ring-1 ring-fill-3 backdrop-blur-md">
          <div className="min-w-0 flex-1">
            <div className="truncate text-footnote font-semibold text-label">{selectedMeta.title}</div>
            <div className="truncate text-[11px] text-label-3">
              {selectedMeta.folder || selectedMeta.excerpt || t("Doppelklick zum Öffnen")}
            </div>
          </div>
          <button
            onClick={() => onOpenNote(selectedMeta.path)}
            className="pressable flex h-6 shrink-0 items-center gap-1 rounded-full bg-primary px-2.5 text-caption font-medium text-on-primary"
          >
            <Eye size={12} weight="bold" />
            <span>{t("Öffnen")}</span>
          </button>
          <button
            aria-label={t("In Obsidian öffnen")}
            title={t("In Obsidian öffnen")}
            onClick={() => onOpenInObsidian(selectedMeta.path)}
            className="pressable flex size-6 shrink-0 items-center justify-center rounded-full bg-fill-2 text-label-2 hover:text-label"
          >
            <ArrowSquareOut size={12} weight="bold" />
          </button>
        </div>
      )}

      {/* Bottom-right zoom controls */}
      <div className="absolute right-2 bottom-2 flex items-center gap-1 rounded-full bg-surface/88 p-0.5 shadow-sm ring-1 ring-fill-3 backdrop-blur-md">
        <button
          aria-label={t("Verkleinern")}
          title={t("Verkleinern")}
          onClick={() => zoomBy(1 / 1.35)}
          className="pressable flex size-6 items-center justify-center rounded-full text-footnote font-semibold text-label-2 hover:bg-fill-2 hover:text-label"
        >
          -
        </button>
        <button
          aria-label={t("Ansicht einpassen")}
          title={t("Ansicht einpassen")}
          onClick={resetView}
          className="pressable flex size-6 items-center justify-center rounded-full text-label-2 hover:bg-fill-2 hover:text-label"
        >
          <Crosshair size={13} weight="bold" />
        </button>
        <button
          aria-label={t("Vergrößern")}
          title={t("Vergrößern")}
          onClick={() => zoomBy(1.35)}
          className="pressable flex size-6 items-center justify-center rounded-full text-label-2 hover:bg-fill-2 hover:text-label"
        >
          <Plus size={12} weight="bold" />
        </button>
      </div>
    </div>
  );
}
