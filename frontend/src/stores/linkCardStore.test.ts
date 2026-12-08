import { describe, expect, it } from "vitest";
import { addLinkCard, getAddedLinkCards, mergeLinkCards } from "./linkCardStore";

const card = (url: string, title = "t") => ({ url, title, description: "" });

describe("linkCardStore", () => {
  it("同じ URL は note 側を優先し、新しい URL だけ足す", () => {
    const base = [card("https://a", "orig")];
    expect(mergeLinkCards(base, [card("https://a", "ws")])).toBe(base);
    const merged = mergeLinkCards(base, [card("https://a", "ws"), card("https://b")]);
    expect(merged.map((c) => c.url)).toEqual(["https://a", "https://b"]);
    expect(merged[0].title).toBe("orig");
  });

  it("ノートごとに保持し、同じ URL は差し替える", () => {
    addLinkCard("n1", card("https://a", "1"));
    addLinkCard("n1", card("https://a", "2"));
    addLinkCard("n1", card("https://b"));
    expect(getAddedLinkCards("n1").map((c) => `${c.url}:${c.title}`)).toEqual(["https://a:2", "https://b:t"]);
    expect(getAddedLinkCards("n2")).toEqual([]);
  });
});
