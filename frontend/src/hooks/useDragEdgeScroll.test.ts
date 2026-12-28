import { describe, expect, it } from "vitest";
import { edgeScrollSpeed } from "./useDragEdgeScroll";

describe("edgeScrollSpeed", () => {
  it("端に近いほど速く、中ほどでは止まる", () => {
    expect(edgeScrollSpeed(450, 900)).toBe(0);
    expect(edgeScrollSpeed(60, 900)).toBeLessThan(0);
    expect(edgeScrollSpeed(10, 900)).toBeLessThan(edgeScrollSpeed(60, 900));
    expect(edgeScrollSpeed(840, 900)).toBeGreaterThan(0);
    expect(edgeScrollSpeed(890, 900)).toBeGreaterThan(edgeScrollSpeed(840, 900));
  });

  it("低い画面でも、中央ではスクロールしない", () => {
    expect(edgeScrollSpeed(100, 200)).toBe(0);
  });
});
