import { useEffect } from "react";

/** 画面の上下の端からこの距離（px）に入ったらスクロールする。 */
const EDGE = 120;
/** 端ちょうどでのスクロール速度（px/秒）。端に近いほど速くする。 */
const MAX_SPEED = 1400;
/** `dragover` はドラッグ中に止まっていても届き続ける。途切れたら画面の外へ出たとみなして止める。 */
const STALE_MS = 500;

/** 端からの距離に応じたスクロール速度（px/秒、上向きは負）。 */
export function edgeScrollSpeed(y: number, viewportHeight: number): number {
  // 低い画面で上下の範囲が重ならないようにする。
  const edge = Math.min(EDGE, viewportHeight / 3);
  const top = (edge - y) / edge;
  const bottom = (y - (viewportHeight - edge)) / edge;
  if (top > 0) return -MAX_SPEED * Math.min(top, 1);
  if (bottom > 0) return MAX_SPEED * Math.min(bottom, 1);
  return 0;
}

/**
 * `active` の間、ドラッグ中のポインターが画面の上下の端に近づいたらページをスクロールする。
 * ブラウザ標準の自動スクロールは反応する幅が狭く、上端は張り付いたタブに隠れて狙いにくいため。
 */
export function useDragEdgeScroll(active: boolean) {
  useEffect(() => {
    if (!active) return;
    let y = 0;
    let lastOver = -Infinity;
    let lastFrame = performance.now();
    // 1px に満たない移動量は切り捨てられるので、持ち越して足す。
    let rest = 0;
    function onDragOver(e: DragEvent) {
      y = e.clientY;
      lastOver = performance.now();
    }
    function step() {
      const now = performance.now();
      const speed = now - lastOver < STALE_MS ? edgeScrollSpeed(y, window.innerHeight) : 0;
      rest = speed === 0 ? 0 : rest + (speed * (now - lastFrame)) / 1000;
      lastFrame = now;
      const delta = Math.trunc(rest);
      if (delta !== 0) {
        rest -= delta;
        window.scrollBy({ top: delta, behavior: "instant" });
      }
      frame = requestAnimationFrame(step);
    }
    let frame = requestAnimationFrame(step);
    document.addEventListener("dragover", onDragOver);
    return () => {
      cancelAnimationFrame(frame);
      document.removeEventListener("dragover", onDragOver);
    };
  }, [active]);
}
