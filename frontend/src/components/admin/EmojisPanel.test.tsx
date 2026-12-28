import { act } from "react";
import { createRoot, Root } from "react-dom/client";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import EmojisPanel from "./EmojisPanel";

const { updateEmoji, renameEmojiCategory } = vi.hoisted(() => ({
  updateEmoji: vi.fn(async (id: string, body: { category?: { to: string } }) => ({
    id,
    category: body.category?.to || null,
    tags: [],
    license: null,
  })),
  renameEmojiCategory: vi.fn(async () => ({ renamed: 1 })),
}));
vi.mock("../../api/client", () => ({
  api: {
    admin: {
      listEmojis: async () => [
        { id: "1", shortcode: "neko", category: "動物", tags: ["cat"], license: null, url: null, created_at: "2026-01-01" },
        { id: "2", shortcode: "inu", category: "動物", tags: [], license: null, url: null, created_at: "2026-01-01" },
        { id: "3", shortcode: "sushi", category: "食べ物", tags: [], license: null, url: null, created_at: "2026-01-01" },
      ],
      getEmojiImportStatus: async () => ({ status: "idle", problems: [] }),
      updateEmoji,
      renameEmojiCategory,
    },
  },
  getErrorMessage: String,
}));
vi.mock("../../contexts/BackgroundImportsContext", () => {
  const value = { emojiImportActive: false, reportEmojiImportStatus: () => {} };
  return { useBackgroundImports: () => value };
});
vi.mock("react-i18next", async (importOriginal) => {
  const value = { t: (key: string) => key, i18n: { language: "ja" } };
  return { ...(await importOriginal<object>()), useTranslation: () => value };
});

let root: Root;
let container: HTMLElement;

beforeAll(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  class Observer {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  vi.stubGlobal("IntersectionObserver", Observer);
  vi.stubGlobal("ResizeObserver", Observer);
});
beforeEach(async () => {
  updateEmoji.mockClear();
  renameEmojiCategory.mockClear();
  container = document.body.appendChild(document.createElement("div"));
  root = createRoot(container);
  await act(async () => root.render(<EmojisPanel />));
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.restoreAllMocks();
});

const button = (text: string) => [...document.querySelectorAll("button")].find((b) => b.textContent === text)!;
const tile = (code: string) => container.querySelector<HTMLElement>(`[aria-label=":${code}:"]`)!;
const titles = () => [...container.querySelectorAll("button[title='admin:emojisPanel.renameCategoryTitle']")].map((b) => b.textContent);
function type(input: HTMLInputElement, value: string) {
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}
async function drag(type: string, target: Element) {
  const event = Object.assign(new Event(type, { bubbles: true, cancelable: true }), {
    dataTransfer: { setData: () => {} },
  });
  await act(async () => {
    target.dispatchEvent(event);
    await new Promise((resolve) => setTimeout(resolve));
  });
}
async function rename(from: string, to: string) {
  act(() => button(from).click());
  type(container.querySelector<HTMLInputElement>("input[aria-label]")!, to);
  await act(async () => button("common:save").click());
}

describe("EmojisPanel の「ローカル」", () => {
  it("クリックで編集ダイアログを開き、変えたカテゴリの差分だけを送る", async () => {
    act(() => tile("neko").click());
    const input = document.querySelector<HTMLInputElement>("[role=dialog] input[list]")!;
    expect(input.value).toBe("動物");
    expect([...input.list!.options].map((o) => o.value).sort()).toEqual(["動物", "食べ物"].sort());
    type(input, "食べ物");
    await act(async () => button("common:save").click());

    expect(updateEmoji).toHaveBeenCalledWith("1", { category: { from: "動物", to: "食べ物" } });
    expect(document.querySelector("[role=dialog]")).toBeNull();
  });

  it("ほかのカテゴリへドラッグすると移し、「未分類」はドラッグ中だけ現れる", async () => {
    expect(container.textContent).not.toContain("home:reactionPicker.uncategorized");
    await drag("dragstart", tile("neko"));
    expect(container.textContent).toContain("home:reactionPicker.uncategorized");
    await drag("dragover", tile("sushi"));
    await drag("drop", tile("sushi"));

    expect(updateEmoji).toHaveBeenCalledWith("1", { category: { from: "動物", to: "食べ物" } });
    expect(container.textContent).not.toContain("home:reactionPicker.uncategorized");
  });

  it("検索で隠れているカテゴリは、ドラッグを始めても現れない", async () => {
    type(container.querySelector<HTMLInputElement>("input[type=text]")!, "cat");
    await drag("dragstart", tile("neko"));
    expect(titles()).toEqual(["動物"]);
    expect(container.textContent).not.toContain("home:reactionPicker.uncategorized");
  });

  it("同じカテゴリへ落としたときは何もしない", async () => {
    await drag("dragstart", tile("neko"));
    await drag("drop", tile("inu"));
    expect(updateEmoji).not.toHaveBeenCalled();
  });

  it("改名は、検索で絞り込んでいてもカテゴリの絵文字すべてを差分の基準として送る", async () => {
    type(container.querySelector<HTMLInputElement>("input[type=text]")!, "cat");
    expect(titles()).toEqual(["動物"]);
    await rename("動物", "どうぶつ");
    expect(renameEmojiCategory).toHaveBeenCalledWith({
      from: "動物",
      to: "どうぶつ",
      emoji_ids: ["1", "2"],
      merge: false,
    });
  });

  it("すでにあるカテゴリ名への改名は、確認を断ったら送らない", async () => {
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);
    await rename("動物", "食べ物");
    expect(confirm).toHaveBeenCalled();
    expect(renameEmojiCategory).not.toHaveBeenCalled();

    confirm.mockReturnValue(true);
    await act(async () => button("common:save").click());
    expect(renameEmojiCategory).toHaveBeenCalledWith(expect.objectContaining({ to: "食べ物", merge: true }));
  });
});
