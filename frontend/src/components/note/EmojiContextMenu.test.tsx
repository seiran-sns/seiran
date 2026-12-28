import { act } from "react";
import { createRoot, Root } from "react-dom/client";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import EmojiContextMenu from "./EmojiContextMenu";

const { lookup } = vi.hoisted(() => ({ lookup: vi.fn() }));
vi.mock("../../api/client", () => ({
  api: { admin: { lookupRemoteEmoji: lookup } },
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
    expect(container.textContent).not.toContain("metadataMissing");
  });

  it("カタログに無い・引けなかったときは、空欄の理由を警告する", async () => {
    lookup.mockRejectedValue(new Error("network"));
    await openImportDialog();

    expect(container.querySelector("textarea")!.value).toBe("");
    expect(container.textContent).toContain("admin:emojiImportDialog.metadataMissing");
  });
});
