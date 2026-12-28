import { act } from "react";
import { createRoot, Root } from "react-dom/client";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import EmojisPanel from "./EmojisPanel";

const { updateEmoji } = vi.hoisted(() => ({ updateEmoji: vi.fn(async () => ({})) }));
vi.mock("../../api/client", () => ({
  api: {
    admin: {
      listEmojis: async () => [
        { id: "1", shortcode: "neko", category: "動物", tags: [], license: null, url: null },
        { id: "2", shortcode: "sushi", category: "食べ物", tags: [], license: null, url: null },
      ],
      getEmojiImportStatus: async () => ({ status: "idle", problems: [] }),
      updateEmoji,
    },
  },
  getErrorMessage: String,
}));
vi.mock("../../contexts/BackgroundImportsContext", () => {
  const value = { reportEmojiImportStatus: () => {} };
  return { useBackgroundImports: () => value };
});
vi.mock("react-i18next", async (importOriginal) => {
  const value = { t: (key: string) => key };
  return { ...(await importOriginal<object>()), useTranslation: () => value };
});

let root: Root;
let container: HTMLElement;

beforeAll(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
});
beforeEach(async () => {
  updateEmoji.mockClear();
  container = document.body.appendChild(document.createElement("div"));
  root = createRoot(container);
  await act(async () => root.render(<EmojisPanel />));
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

const button = (text: string) => [...container.querySelectorAll("button")].find((b) => b.textContent === text)!;

describe("EmojisPanel の編集", () => {
  it("カテゴリを変えると、カテゴリの差分だけを送る", async () => {
    act(() => button("admin:emojisPanel.editButton").click());
    // 1つ目は追加フォーム、2つ目が編集欄。
    const input = container.querySelectorAll<HTMLInputElement>("input[list]")[1];
    expect(input.value).toBe("動物");
    expect([...input.list!.options].map((o) => o.value).sort()).toEqual(["動物", "食べ物"].sort());

    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "食べ物");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => button("common:save").click());

    expect(updateEmoji).toHaveBeenCalledWith("1", { category: { from: "動物", to: "食べ物" } });
  });
});
