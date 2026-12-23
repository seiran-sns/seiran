import { test, expect, type APIRequestContext } from "@playwright/test";
import { registerUserViaApi, seedAuth } from "../fixtures/api-helpers";
import { startStubFediServer, type StubFediServer } from "../fixtures/stub-fedi-server";
import { BACKEND_URL as SEIRAN_BASE_URL } from "../ports.ts";

// 並列実行中の他specの投稿もGTLに乗るため、数ページ遡って探す。
async function findNoteId(request: APIRequestContext, token: string, text: string): Promise<string | undefined> {
  let untilId = "";
  for (let page = 0; page < 5; page++) {
    const res = await request.get(`/api/notes/global-timeline?limit=100${untilId && `&until_id=${untilId}`}`, {
      headers: { Authorization: `Bearer ${token}` },
    });
    if (!res.ok()) return undefined;
    const notes = (await res.json()) as { id: string; text: string }[];
    const found = notes.find((n) => n.text === text);
    if (found) return found.id;
    if (notes.length < 100) return undefined;
    untilId = notes[notes.length - 1].id;
  }
  return undefined;
}

test.describe("Fedi受信投稿の編集の反映", () => {
  let fedi: StubFediServer;

  test.beforeEach(async () => {
    fedi = await startStubFediServer();
  });

  test.afterEach(async () => {
    await fedi.close();
  });

  test("表示中の投稿が編集後の本文に変わり、編集履歴で元の本文を見られる", async ({ page, request }) => {
    const alice = await registerUserViaApi(request, "e2eremoteedit");
    const before = `編集前 ${Date.now()}`;
    const after = `編集後 ${Date.now()}`;
    const apId = await fedi.sendCreateNote(SEIRAN_BASE_URL, alice.username, before, { visibility: "public" });
    let id: string | undefined;
    await expect
      .poll(async () => (id = await findNoteId(request, alice.token, before)), { timeout: 15_000 })
      .toBeTruthy();

    await seedAuth(page, alice.token);
    await page.goto(`/notes/${id}`);
    await expect(page.getByText(before)).toBeVisible();

    await fedi.sendUpdateNote(SEIRAN_BASE_URL, apId, after, new Date());
    await expect(page.getByText(after)).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText(before)).toHaveCount(0);

    await page.getByRole("button", { name: /編集済み/ }).first().click();
    const dialog = page.getByRole("dialog", { name: "編集履歴" });
    await expect(dialog.getByText(after)).toBeVisible();
    await expect(dialog.getByText(before)).toBeVisible();
  });

  test("updatedの無いUpdateと、投稿者以外からのUpdateは反映しない", async ({ request }) => {
    const alice = await registerUserViaApi(request, "e2eremoteeditforge");
    const impostor = await startStubFediServer();
    try {
      const text = `編集なりすまし ${Date.now()}`;
      const apId = await fedi.sendCreateNote(SEIRAN_BASE_URL, alice.username, text, { visibility: "public" });
      let id: string | undefined;
      await expect
        .poll(async () => (id = await findNoteId(request, alice.token, text)), { timeout: 15_000 })
        .toBeTruthy();

      await impostor.sendUpdateNote(SEIRAN_BASE_URL, apId, "なりすまし", new Date());
      await fedi.sendUpdateNote(SEIRAN_BASE_URL, apId, "updated無し");
      // 反映されないことの確認なので、ジョブが一巡する時間だけ待つ。
      await new Promise((r) => setTimeout(r, 3_000));
      const res = await request.get(`/api/notes/${id}`, { headers: { Authorization: `Bearer ${alice.token}` } });
      expect(res.ok()).toBeTruthy();
      const note = (await res.json()) as { text: string; editedAt?: string };
      expect(note.text).toBe(text);
      expect(note.editedAt).toBeUndefined();
    } finally {
      await impostor.close();
    }
  });
});
