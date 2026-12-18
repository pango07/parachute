"use client";

import { type RefObject, useEffect, useRef, useState } from "react";

export type P = { x: number; y: number };

export const clamp01 = (v: number) => Math.min(1, Math.max(0, v));
export const ease = (v: number) => (v < 0.5 ? 2 * v * v : 1 - (-2 * v + 2) ** 2 / 2);
/** Where `t` is between `start` and `end`, from 0 to 1. */
export const span = (t: number, start: number, end: number) => clamp01((t - start) / (end - start));
/** The first part of `line` by words, at least one word. */
export const words = (line: string, k: number) => {
  const all = line.split(" ");
  return all.slice(0, Math.max(1, Math.ceil(all.length * k))).join(" ");
};
export const lerp = (a: P, b: P, k: number): P => ({ x: a.x + (b.x - a.x) * k, y: a.y + (b.y - a.y) * k });

export type Scene = {
  /** Draws the moment `t` seconds into the loop. */
  frame: (t: number, now: number) => void;
  /** Draws the finished scene, for reduced motion and before the first frame. */
  still: () => void;
};

/**
 * Plays `scene` in a loop of `length` seconds while it is on screen, the tab
 * is visible, motion is allowed and it isn't `paused`. Returns whether the
 * reader asked for reduced motion.
 */
export function useTimeline(root: RefObject<HTMLElement | null>, build: (el: HTMLElement) => Scene, length: number, paused: boolean) {
  const [reduced, setReduced] = useState(false);
  const pausedRef = useRef(paused);
  pausedRef.current = paused;
  const update = useRef<() => void>(() => {});

  useEffect(() => {
    const el = root.current!;
    const scene = build(el);
    const motion = matchMedia("(prefers-reduced-motion: reduce)");
    let playing = false, visible = true, frame = 0, clock = 0, last = 0;
    const loop = (now: number) => {
      clock += Math.min(0.05, Math.max(0, now - last) / 1000);
      last = now;
      scene.frame(clock % length, now);
      frame = requestAnimationFrame(loop);
    };
    update.current = () => {
      const shouldPlay = !motion.matches && !pausedRef.current && visible && !document.hidden;
      setReduced(motion.matches);
      if (shouldPlay && !playing) { last = performance.now(); frame = requestAnimationFrame(loop); }
      if (!shouldPlay && playing) cancelAnimationFrame(frame);
      if (motion.matches) scene.still();
      playing = shouldPlay;
    };
    const onChange = () => update.current();
    motion.addEventListener("change", onChange);
    document.addEventListener("visibilitychange", onChange);
    const observer = new IntersectionObserver(([entry]) => { visible = entry.isIntersecting; update.current(); });
    observer.observe(el);
    scene.still();
    update.current();
    return () => {
      cancelAnimationFrame(frame);
      observer.disconnect();
      motion.removeEventListener("change", onChange);
      document.removeEventListener("visibilitychange", onChange);
    };
    // The scene is built once; `build` closes over nothing that changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => update.current(), [paused]);
  return reduced;
}
