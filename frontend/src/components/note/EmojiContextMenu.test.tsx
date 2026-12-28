import { act } from "react";
import { createRoot, Root } from "react-dom/client";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import EmojiContextMenu from "./EmojiContextMenu";

const { lookup } = vi.hoisted(() => ({ lookup: vi.fn() }));
vi.mock("../../api/client", () => ({
  api: { admin: { lookupRemoteEmoji: lookup, listEmojis: async () => [{ category: "動物" }, { category: null }, { category: "動物" }] } },
  getErrorMessage: String,
}));
vi.mock("../../contexts/AuthContext", () => ({ useAuth: () => ({ user: { role: "admin" } }) }));
vi.mock("../../lib/customEmojis", () => ({ fetchCustomEmojiShortcodes: async () => new Set<string>() }));
vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (key: string) => key }) }));
vi.mock("../common/Modal", () => ({ default: ({ children }: { children: React.ReactNode }) => <div>{children}</div> }));

let root: Root | null = null;
let container: HTMLElement;

beforeAll(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
});
beforeEach(() => {
  lookup.mockReset();
  container = document.body.appendChild(document.createElement("div"));
});
afterEach(() => {
  act(() => root?.unmount());
  root = null;
  container.remove();
});

async function openImportDialog() {
  root = createRoot(container);
  await act(async () =>
    root!.render(
      <EmojiContextMenu shortcode="neko" imageUrl="https://img.example/neko.png" host="remote.example">
        <img alt="neko" />
      </EmojiContextMenu>
    )
  );
  act(() => {
    container.querySelector("img")!.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
  });
  const item = [...document.querySelectorAll("button")].find((b) => b.textContent === "home:emojiContextMenu.importButton");
  await act(async () => item!.click());
}

describe("EmojiContextMenu のインポート画面", () => {
  it("カタログのタグとライセンスを初期表示する", async () => {
    lookup.mockResolvedValue({ domain: "remote.example", tags: ["猫", "cat"], license: "CC BY 4.0" });
    await openImportDialog();

    expect(lookup).toHaveBeenCalledWith({
      shortcode: "neko",
      imageUrl: "https://img.example/neko.png",
      domain: "remote.example",
    });
    expect(container.querySelector("textarea")!.value).toBe("CC BY 4.0");
    expect([...container.querySelectorAll("input")].map((i) => i.value)).toContain("猫 cat");
    // 登録済みの絵文字のカテゴリを、重複なく入力候補に出す。
    expect([...container.querySelectorAll("datalist option")].map((o) => o.getAttribute("value"))).toEqual(["動物"]);
  });

  it("カタログを引く通信に失敗したときは、エラーを表示して開く", async () => {
    lookup.mockRejectedValue(new Error("network"));
    await openImportDialog();

    expect(container.querySelector("textarea")!.value).toBe("");
    expect(container.textContent).toContain("network");
  });
});
