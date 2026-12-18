import { test, expect } from "@playwright/test";
import { registerUserViaApi } from "../fixtures/api-helpers";
import { startStubFediServer, type StubFediServer } from "../fixtures/stub-fedi-server";
import { BACKEND_URL as SEIRAN_BASE_URL } from "../ports.ts";

// リモート投稿は、どの経路で取り込んでも同じ保存処理を通り、送信側が申告した
// `seiranPost`（本文・リンクカード）が使われること。取得経路ごとに保存処理が別々にあると、
// 経路によって改行・リンクカードが欠けた投稿になる。

const PUBLIC = "https://www.w3.org/ns/activitystreams#Public";

type ContextNote = { text: string; linkCards?: { url: string; title: string }[] };

async function findGlobalNoteId(request: import("@playwright/test").APIRequestContext, token: string, text: string) {
  let untilId: string | undefined;
  for (let page = 0; page < 5; page++) {
    const url = untilId ? `/api/notes/global-timeline?limit=100&until_id=${untilId}` : "/api/notes/global-timeline?limit=100";
    const res = await request.get(url, { headers: { Authorization: `Bearer ${token}` } });
    if (!res.ok()) return undefined;
    const notes = (await res.json()) as { id: string; text: string }[];
    const found = notes.find((note) => note.text === text);
    if (found) return found.id;
    if (notes.length < 100) return undefined;
    untilId = notes[notes.length - 1].id;
  }
  return undefined;
}

test.describe("リモート投稿の取り込み経路", () => {
  let fedi: StubFediServer;

  test.beforeEach(async () => {
    fedi = await startStubFediServer();
  });

  test.afterEach(async () => {
    await fedi.close();
  });

  test("ノート詳細の前後取得（outbox）で取り込んだ投稿も seiranPost の本文とリンクカードを使う", async ({ request }) => {
    const alice = await registerUserViaApi(request, "e2ectxsp");
    const stamp = Date.now();
    const anchorText = `前後取得の起点 ${stamp}`;
    const earlierBody = `前後取得の1行目 ${stamp}\n2行目`;
    const cardUrl = `https://example.com/context-card-${stamp}`;
    fedi.setOutboxNotes([
      {
        type: "Note",
        id: `${fedi.url}/notes/earlier-${stamp}`,
        attributedTo: fedi.actorUri,
        // 標準フィールドだけから作ると、改行が落ちてリンクカードも作られない本文。
        content: `<p>${earlierBody.replace("\n", " ")} <a href="${cardUrl}">${cardUrl}</a></p>`,
        published: new Date(stamp - 60_000).toISOString(),
        to: [PUBLIC],
        cc: [],
        seiranPost: {
          body: earlierBody,
          emojiMap: {},
          linkCards: [{ url: cardUrl, title: `カード ${stamp}`, description: "説明" }],
          visibility: "public",
          attachments: [],
          counterpartAuthorId: "did:plc:e2econtextseiranpost",
        },
      },
    ]);
    await fedi.sendCreateNote(SEIRAN_BASE_URL, alice.username, anchorText, { visibility: "public" });

    let anchorId: string | undefined;
    await expect
      .poll(
        async () => {
          anchorId = await findGlobalNoteId(request, alice.token, anchorText);
          return anchorId !== undefined;
        },
        { timeout: 15_000 },
      )
      .toBeTruthy();

    // 未フォローのリモートアクターの投稿を開くと、outbox から前後の投稿を取り込む。
    let earlier: ContextNote | undefined;
    await expect
      .poll(
        async () => {
          const res = await request.get(`/api/notes/${anchorId}/context`, {
            headers: { Authorization: `Bearer ${alice.token}` },
          });
          if (!res.ok()) return false;
          const body = (await res.json()) as { before: ContextNote[] };
          earlier = body.before.find((n) => n.text.startsWith(`前後取得の1行目 ${stamp}`));
          return earlier !== undefined;
        },
        { timeout: 15_000 },
      )
      .toBeTruthy();

    expect(earlier!.text).toBe(earlierBody);
    expect(earlier!.linkCards?.map((c) => c.url)).toEqual([cardUrl]);
    expect(earlier!.linkCards?.[0].title).toBe(`カード ${stamp}`);
  });
});
