import { describe, expect, it, vi } from "vitest";
import type { Note } from "../api/client";
import { normalizeNote } from "../api/types";
import { addLinkCard, getAddedLinkCards } from "./linkCardStore";
import { markNoteEdited, mergeEdit } from "./noteEditStore";

vi.mock("../api/client", () => ({ api: { notes: { get: vi.fn() } } }));

const note = (over: Partial<Note>): Note => ({
  ...normalizeNote({ id: "1", text: "元", createdAt: "2026-12-23T00:00:00Z" }),
  ...over,
});

describe("noteEditStore", () => {
  it("新しい編集だけを反映し、リアクション等は元のノートのものを残す", () => {
    const base = note({ repostCount: 3 });
    const edit = note({ text: "後", editedAt: "2026-12-23T00:01:00Z", repostCount: 0 });
    expect(mergeEdit(base, edit)).toMatchObject({ text: "後", repostCount: 3, editedAt: edit.editedAt });
    expect(mergeEdit(base, undefined)).toBe(base);
    const newer = note({ text: "さらに後", editedAt: "2026-12-23T00:02:00+00:00" });
    expect(mergeEdit(newer, edit)).toBe(newer);
  });

  it("編集の知らせで、編集前に届いたリンクカードを捨てる", () => {
    addLinkCard("e1", { url: "https://a", title: "t", description: "" });
    markNoteEdited("e1");
    expect(getAddedLinkCards("e1")).toEqual([]);
  });
});
