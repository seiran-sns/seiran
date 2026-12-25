import { test, expect } from "@playwright/test";
import { registerUserViaApi, seedAuth } from "../fixtures/api-helpers";

test("自分の投稿を1回だけ編集でき、リンク等を変えようとすると理由が出る", async ({ page, request }) => {
  const alice = await registerUserViaApi(request, "e2eownedit");
  const before = `編集前 ${Date.now()}`;
  const res = await request.post("/api/notes/create", {
    headers: { Authorization: `Bearer ${alice.token}` },
    data: { text: before, deliver_to_fedi: false, deliver_to_bsky: false },
  });
  const id = (await res.json()).id as string;

  await seedAuth(page, alice.token);
  await page.goto(`/notes/${id}`);
  const card = page.locator("article", { hasText: before });
  await card.getByRole("button", { name: "⋯" }).click();
  await card.getByRole("button", { name: "📝 編集", exact: true }).click();

  const dialog = page.getByRole("dialog", { name: "投稿を編集" });
  const editor = dialog.locator('[contenteditable="true"]');
  await expect(editor).toContainText(before);
  await expect(dialog.getByRole("button", { name: "保存" })).toBeDisabled();

  await editor.click();
  await page.keyboard.press("ControlOrMeta+A");
  await page.keyboard.type("追記 #tag ");
  await dialog.getByRole("button", { name: "保存" }).click();
  await expect(dialog.getByRole("alert")).toContainText("ハッシュタグ");

  const after = `編集後 ${Date.now()}`;
  await editor.click();
  await page.keyboard.press("ControlOrMeta+A");
  await page.keyboard.type(after);
  await dialog.getByRole("button", { name: "保存" }).click();
  await expect(dialog).toHaveCount(0);

  const edited = page.locator("article", { hasText: after });
  await expect(edited.getByRole("button", { name: "編集済み" })).toBeVisible();
  await edited.getByRole("button", { name: "⋯" }).click();
  await expect(edited.getByRole("button", { name: "🗑️ 削除" })).toBeVisible();
  await expect(edited.getByRole("button", { name: "📝 編集", exact: true })).toHaveCount(0);
});
