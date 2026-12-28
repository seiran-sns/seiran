import { test, expect } from "@playwright/test";
import { registerUserViaApi, seedAuth } from "../fixtures/api-helpers";
import { startStubFediServer, type StubFediServer } from "../fixtures/stub-fedi-server";
import { BACKEND_URL as SEIRAN_BASE_URL } from "../ports.ts";

test("ローカルユーザー同士のDM送受信・タイムライン除外・既読バッジ", async ({ page, request, browser }) => {
  const alice = await registerUserViaApi(request, "e2dmalice");
  const bob = await registerUserViaApi(request, "e2dmbob");

  const text = `DMテスト ${Date.now()}`;
  const createRes = await request.post("/api/notes/create", {
    headers: { Authorization: `Bearer ${alice.token}` },
    data: { text, visibility: "direct", recipient_actor_ids: [bob.actorId] },
  });
  expect(createRes.ok(), `DM作成失敗: ${createRes.status()} ${await createRes.text()}`).toBeTruthy();
  const created = await createRes.json();

  // bobがまだ開いていない間に2件目を送る。既読カーソルが「最古のメッセージID」ではなく
  // 「最新のメッセージID」を指すことを確認するための下準備（過去の実装ミスの回帰防止）。
  const text2 = `DMテスト2 ${Date.now()}`;
  const createRes2 = await request.post("/api/notes/create", {
    headers: { Authorization: `Bearer ${alice.token}` },
    data: { text: text2, visibility: "direct", recipient_actor_ids: [bob.actorId], reply_to_id: created.id },
  });
  expect(createRes2.ok(), `DM作成2失敗: ${createRes2.status()} ${await createRes2.text()}`).toBeTruthy();

  // direct投稿はホームタイムラインに一切現れない（フロントは常にexclude_directを付与する）。
  await seedAuth(page, alice.token);
  await page.goto("/");
  await expect(page.getByText(text)).toHaveCount(0, { timeout: 10_000 });

  // bob側: メッセージ履歴に表示され、左ペインのメッセージバッジに未読数が出る。
  const bobContext = await browser.newContext();
  const bobPage = await bobContext.newPage();
  await seedAuth(bobPage, bob.token);
  await bobPage.goto("/");
  await expect(bobPage.getByRole("link", { name: /メッセージ/ })).toBeVisible({ timeout: 10_000 });

  await bobPage.goto(`/messages/${created.id}`);
  // セッション一覧プレビューにも同じ文言が表示されるため、メッセージ履歴側（最初の要素）に絞る。
  await expect(bobPage.getByText(text).first()).toBeVisible({ timeout: 15_000 });
  await expect(bobPage.getByText(text2).first()).toBeVisible({ timeout: 15_000 });

  // 2件（最古・最新）とも受信済みの状態で既読処理すると、バッジが0になる
  // （既読カーソルが最新メッセージIDを指していないと、ここが0にならない）。
  await expect
    .poll(async () => {
      const res = await request.get("/api/dm/unread-count", { headers: { Authorization: `Bearer ${bob.token}` } });
      const body = await res.json();
      return body.count;
    }, { timeout: 15_000 })
    .toBe(0);

  await bobContext.close();
});

test("返信送信後に自分のメッセージが重複表示されない", async ({ page, request }) => {
  const alice = await registerUserViaApi(request, "e2dmdupA");
  const bob = await registerUserViaApi(request, "e2dmdupB");

  const createRes = await request.post("/api/notes/create", {
    headers: { Authorization: `Bearer ${alice.token}` },
    data: { text: "最初のメッセージ", visibility: "direct", recipient_actor_ids: [bob.actorId] },
  });
  expect(createRes.ok()).toBeTruthy();
  const created = await createRes.json();

  await seedAuth(page, alice.token);
  await page.goto(`/messages/${created.id}`);
  await expect(page.getByText("最初のメッセージ").first()).toBeVisible({ timeout: 15_000 });

  const replyText = `重複チェック返信 ${Date.now()}`;
  await page.getByPlaceholder("メッセージを入力…").fill(replyText);
  await page.getByRole("button", { name: "送信" }).click();

  // 送信直後の手動追加とWS再取得（registerDirectMessage）が競合しても、同じメッセージが
  // 2つ（右寄せ+左寄せ）描画されないこと。
  await expect(page.getByText(replyText)).toHaveCount(1, { timeout: 10_000 });
});

test("スレッド一覧とメッセージのアイコン・名前からフォロースイッチと対ユーザー操作メニューを使える", async ({ page, request }) => {
  const alice = await registerUserViaApi(request, "e2dmactA");
  const bob = await registerUserViaApi(request, "e2dmactB");

  const createRes = await request.post("/api/notes/create", {
    headers: { Authorization: `Bearer ${bob.token}` },
    data: { text: "操作メニュー確認", visibility: "direct", recipient_actor_ids: [alice.actorId] },
  });
  expect(createRes.ok(), await createRes.text()).toBeTruthy();
  const created = await createRes.json();

  await seedAuth(page, alice.token);
  await page.goto("/messages");

  // 一覧: 名前のホバーで出るスイッチを押すとフォローし、画面は移らない。
  const row = page.getByRole("listitem").filter({ hasText: "操作メニュー確認" });
  const name = row.getByRole("link", { name: bob.username, exact: true }).last();
  await name.hover();
  await row.getByRole("button", { name: "未フォロー" }).click();
  await expect(row.getByRole("button", { name: "フォロー済み" })).toBeVisible();
  await expect(page).toHaveURL(/\/messages$/);

  // 一覧: 右クリックでメニュー、クリックでスレッドを開く。
  await name.click({ button: "right" });
  await expect(page.getByRole("button", { name: "ミュート", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "IDをコピー", exact: true })).toBeVisible();
  await page.keyboard.press("Escape");
  await name.click();
  await expect(page).toHaveURL(new RegExp(`/messages/${created.id}$`));

  // メッセージ: 送信者アイコンはプロフィールへのリンクで、右クリックで同じメニューが出る。
  const avatar = page.locator(`a[href="/@${bob.username}"]`).first();
  await avatar.click({ button: "right" });
  await expect(page.getByRole("button", { name: "ミュート", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "リアクション", exact: true })).toHaveCount(0);
});

test("DMのポストURLに直接アクセスすると、可視であればメッセージスレッドURLへリダイレクトされる", async ({ page, request }) => {
  const alice = await registerUserViaApi(request, "e2dmredirA");
  const bob = await registerUserViaApi(request, "e2dmredirB");

  const createRes = await request.post("/api/notes/create", {
    headers: { Authorization: `Bearer ${alice.token}` },
    data: { text: `リダイレクトテスト ${Date.now()}`, visibility: "direct", recipient_actor_ids: [bob.actorId] },
  });
  expect(createRes.ok()).toBeTruthy();
  const created = await createRes.json();

  // DMは投稿として表示しないポリシー（seiranではdirectをタイムライン・パーマリンクに
  // 出さない）。当事者（bob）が/notes/:idへ直接アクセスしても、投稿詳細としては
  // 描画されず、対応するメッセージスレッドURLへ差し替わる。
  await seedAuth(page, bob.token);
  await page.goto(`/notes/${created.id}`);
  await expect(page).toHaveURL(new RegExp(`/messages/${created.id}$`), { timeout: 10_000 });
});

test.describe("3人以上のスレッドでの宛先表示", () => {
  test("3人以上の参加者がいるスレッドではメッセージごとに宛先アイコンが表示される", async ({ page, request }) => {
    const alice = await registerUserViaApi(request, "e2dmtoA");
    const bob = await registerUserViaApi(request, "e2dmtoB");
    const charlie = await registerUserViaApi(request, "e2dmtoC");

    const groupText = `グループDM宛先表示テスト ${Date.now()}`;
    const createRes = await request.post("/api/notes/create", {
      headers: { Authorization: `Bearer ${alice.token}` },
      data: { text: groupText, visibility: "direct", recipient_actor_ids: [bob.actorId, charlie.actorId] },
    });
    expect(createRes.ok(), `グループDM作成失敗: ${createRes.status()} ${await createRes.text()}`).toBeTruthy();
    const created = await createRes.json();

    await seedAuth(page, alice.token);
    await page.goto(`/messages/${created.id}`);
    await expect(page.getByText(groupText).first()).toBeVisible({ timeout: 15_000 });

    // 「宛先:」ラベルと、宛先2人分（bob・charlie）のアバターが表示される。
    await expect(page.getByText("宛先:").first()).toBeVisible();
    const recipientAvatars = page.locator(`[title*="@${bob.username}"], [title*="@${charlie.username}"]`);
    await expect(recipientAvatars).toHaveCount(2);
  });

  test("2人だけのスレッドでは宛先アイコンが表示されない", async ({ page, request }) => {
    const alice = await registerUserViaApi(request, "e2dmto1A");
    const bob = await registerUserViaApi(request, "e2dmto1B");

    const dmText = `1対1DM宛先非表示テスト ${Date.now()}`;
    const createRes = await request.post("/api/notes/create", {
      headers: { Authorization: `Bearer ${alice.token}` },
      data: { text: dmText, visibility: "direct", recipient_actor_ids: [bob.actorId] },
    });
    expect(createRes.ok()).toBeTruthy();
    const created = await createRes.json();

    await seedAuth(page, alice.token);
    await page.goto(`/messages/${created.id}`);
    await expect(page.getByText(dmText).first()).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText("宛先:")).toHaveCount(0);
  });
});

test("通常ポストへの返信としてDMを開始するとスレッド起点が最初のDM投稿になる", async ({ request }) => {
  const alice = await registerUserViaApi(request, "e2dmthreadA");
  const bob = await registerUserViaApi(request, "e2dmthreadB");

  const originalText = `通常投稿 ${Date.now()}`;
  const originalRes = await request.post("/api/notes/create", {
    headers: { Authorization: `Bearer ${alice.token}` },
    data: { text: originalText, deliver_to_fedi: false, deliver_to_bsky: false, visibility: "public" },
  });
  expect(originalRes.ok()).toBeTruthy();
  const original = await originalRes.json();

  // 通常投稿への返信としてdirectを開始する。
  const dmRes = await request.post("/api/notes/create", {
    headers: { Authorization: `Bearer ${bob.token}` },
    data: {
      text: `DM開始 ${Date.now()}`,
      visibility: "direct",
      recipient_actor_ids: [alice.actorId],
      reply_to_id: original.id,
    },
  });
  expect(dmRes.ok(), `DM開始失敗: ${dmRes.status()} ${await dmRes.text()}`).toBeTruthy();
  const dm = await dmRes.json();

  // 同じスレッド内でさらに返信する。
  const replyRes = await request.post("/api/notes/create", {
    headers: { Authorization: `Bearer ${alice.token}` },
    data: {
      text: `DM返信 ${Date.now()}`,
      visibility: "direct",
      recipient_actor_ids: [bob.actorId],
      reply_to_id: dm.id,
    },
  });
  expect(replyRes.ok(), `DM返信失敗: ${replyRes.status()} ${await replyRes.text()}`).toBeTruthy();

  // セッション一覧のthreadRootPostIdが「最初のDM投稿」であり、元の通常投稿ではないこと。
  const sessionsRes = await request.get("/api/dm/sessions", { headers: { Authorization: `Bearer ${alice.token}` } });
  expect(sessionsRes.ok()).toBeTruthy();
  const sessions = await sessionsRes.json();
  const session = sessions.find((s: { threadRootPostId: string }) => s.threadRootPostId === dm.id);
  expect(session, "DM開始投稿がスレッド起点になっているセッションが見つからない").toBeTruthy();

  const messagesRes = await request.get(`/api/dm/sessions/${dm.id}/messages`, {
    headers: { Authorization: `Bearer ${alice.token}` },
  });
  expect(messagesRes.ok()).toBeTruthy();
  const messages = await messagesRes.json();
  // 元の通常投稿(original.id)はメッセージ履歴に含まれない（起点はDM投稿自身）。
  expect(messages.some((m: { id: string }) => m.id === original.id)).toBeFalsy();
  expect(messages.length).toBe(2);
});

test.describe("Fedi宛DM配送", () => {
  let fedi: StubFediServer;

  test.beforeEach(async () => {
    fedi = await startStubFediServer();
  });

  test.afterEach(async () => {
    await fedi.close();
  });

  test("宛先アクターのみへ配送され、フォロワー全体には配送されない", async ({ request }) => {
    const alice = await registerUserViaApi(request, "e2dmfedi");
    await fedi.sendFollow(SEIRAN_BASE_URL, alice.username);
    await expect
      .poll(() => fedi.receivedActivities().some((a) => a.type === "Accept"), { timeout: 15_000 })
      .toBeTruthy();

    // 全スタブFediサーバーが同一のusername("e2efedibot")を使うため、他の並行実行中テストの
    // スタブアクターと区別するには、動的ポート込みのhost（例: "127.0.0.1:54321"）で
    // 完全一致するdomainを持つものだけに絞り込む必要がある。
    const fediHost = new URL(fedi.actorUri).host;
    const searchRes = await request.get(`/api/actors/search?q=${fediHost}`, {
      headers: { Authorization: `Bearer ${alice.token}` },
    });
    const suggestions = (await searchRes.json()) as { actor_id: string; domain: string }[];
    const match = suggestions.find((s) => s.domain === fediHost);
    expect(match, "スタブFediアクターがDB上で見つからない").toBeTruthy();
    const fediActorId = match!.actor_id;

    const text = `Fedi DMテスト ${Date.now()}`;
    const createRes = await request.post("/api/notes/create", {
      headers: { Authorization: `Bearer ${alice.token}` },
      data: { text, visibility: "direct", recipient_actor_ids: [fediActorId] },
    });
    expect(createRes.ok(), `DM作成失敗: ${createRes.status()} ${await createRes.text()}`).toBeTruthy();

    await expect
      .poll(
        () => fedi.receivedActivities().some((a) => a.type === "Create" && (a.object as any)?.content?.includes(text)),
        { timeout: 15_000 },
      )
      .toBeTruthy();

    const activity = fedi
      .receivedActivities()
      .find((a) => a.type === "Create" && (a.object as any)?.content?.includes(text)) as any;
    // 宛先はスタブアクター本人のURIのみで、フォロワーコレクションではない。
    expect(activity.to).toEqual([fedi.actorUri]);
    expect(activity.cc ?? []).toEqual([]);
  });

  test("Fedi受信のdirect投稿がDMセッションに現れる", async ({ request }) => {
    const alice = await registerUserViaApi(request, "e2dmfedirecv");

    const text = `Fedi DM受信テスト ${Date.now()}`;
    await fedi.sendCreateNote(SEIRAN_BASE_URL, alice.username, text);

    // Inbox受信は非同期処理（Job::InboundActivityProcess）のため反映を待つ。
    await expect
      .poll(
        async () => {
          const res = await request.get("/api/dm/sessions", { headers: { Authorization: `Bearer ${alice.token}` } });
          if (!res.ok()) return false;
          const sessions = (await res.json()) as { lastMessage: { text: string } }[];
          return sessions.some((s) => s.lastMessage.text === text);
        },
        { timeout: 15_000 },
      )
      .toBeTruthy();

    const unreadRes = await request.get("/api/dm/unread-count", { headers: { Authorization: `Bearer ${alice.token}` } });
    expect((await unreadRes.json()).count).toBeGreaterThan(0);
  });
});

test("ミュート・ブロックした相手からのDMは一覧にも未読バッジにも現れない", async ({ request }) => {
  const alice = await registerUserViaApi(request, "e2dmmutea");
  const bob = await registerUserViaApi(request, "e2dmmuteb");
  const carol = await registerUserViaApi(request, "e2dmmutec");

  const sendDm = async (fromToken: string, toActorId: string, text: string) => {
    const res = await request.post("/api/notes/create", {
      headers: { Authorization: `Bearer ${fromToken}` },
      data: { text, visibility: "direct", recipient_actor_ids: [toActorId] },
    });
    expect(res.ok(), `DM作成失敗: ${res.status()} ${await res.text()}`).toBeTruthy();
  };

  const sessionTexts = async (token: string) => {
    const res = await request.get("/api/dm/sessions", { headers: { Authorization: `Bearer ${token}` } });
    expect(res.ok()).toBeTruthy();
    const sessions = (await res.json()) as { lastMessage: { text: string } }[];
    return sessions.map((s) => s.lastMessage.text);
  };

  const unreadCount = async (token: string) => {
    const res = await request.get("/api/dm/unread-count", { headers: { Authorization: `Bearer ${token}` } });
    expect(res.ok()).toBeTruthy();
    return (await res.json()).count as number;
  };

  const textFromBob = `bob→alice ${Date.now()}`;
  const textFromCarol = `carol→alice ${Date.now()}`;
  await sendDm(bob.token, alice.actorId, textFromBob);
  await sendDm(carol.token, alice.actorId, textFromCarol);

  // ミュート・ブロック前: 両方のセッションが見え、未読数も2件。
  await expect
    .poll(async () => sessionTexts(alice.token), { timeout: 10_000 })
    .toEqual(expect.arrayContaining([textFromBob, textFromCarol]));
  expect(await unreadCount(alice.token)).toBe(2);

  // bobをミュート: bobとのセッションだけ一覧・未読数から消える。
  const muteRes = await request.post("/api/mutes/create", {
    headers: { Authorization: `Bearer ${alice.token}` },
    data: { target: bob.username },
  });
  expect(muteRes.ok(), `ミュート失敗: ${muteRes.status()} ${await muteRes.text()}`).toBeTruthy();

  await expect
    .poll(async () => sessionTexts(alice.token), { timeout: 10_000 })
    .not.toEqual(expect.arrayContaining([textFromBob]));
  expect(await sessionTexts(alice.token)).toEqual(expect.arrayContaining([textFromCarol]));
  expect(await unreadCount(alice.token)).toBe(1);

  // carolもブロック: 残っていたセッションも消え、未読数は0になる。
  const blockRes = await request.post("/api/blocks/create", {
    headers: { Authorization: `Bearer ${alice.token}` },
    data: { target: carol.username },
  });
  expect(blockRes.ok(), `ブロック失敗: ${blockRes.status()} ${await blockRes.text()}`).toBeTruthy();

  await expect
    .poll(async () => sessionTexts(alice.token), { timeout: 10_000 })
    .toEqual([]);
  expect(await unreadCount(alice.token)).toBe(0);

  // ミュート解除でbobとのセッションが復帰する。
  const unmuteRes = await request.post("/api/mutes/delete", {
    headers: { Authorization: `Bearer ${alice.token}` },
    data: { target: bob.username },
  });
  expect(unmuteRes.ok(), `ミュート解除失敗: ${unmuteRes.status()} ${await unmuteRes.text()}`).toBeTruthy();

  await expect
    .poll(async () => sessionTexts(alice.token), { timeout: 10_000 })
    .toEqual(expect.arrayContaining([textFromBob]));
  expect(await unreadCount(alice.token)).toBe(1);
});

// DMのメッセージ一覧は以前、引用元の埋め込み（`quote`）を付けておらず、DM内で公開投稿を
// 引用しても引用カードが表示されなかった（ノート組み立ての共通化で解消）。
test("DMで公開投稿を引用すると、メッセージ一覧に引用元が埋め込まれる", async ({ request }) => {
  const alice = await registerUserViaApi(request, "e2edmquotea");
  const bob = await registerUserViaApi(request, "e2edmquoteb");
  const aliceAuth = { Authorization: `Bearer ${alice.token}` };

  const publicRes = await request.post("/api/notes/create", {
    headers: aliceAuth,
    data: { text: "DMで引用される公開投稿", deliver_to_fedi: false, deliver_to_bsky: false },
  });
  expect(publicRes.ok(), await publicRes.text()).toBeTruthy();
  const publicNote = await publicRes.json();

  const dmRes = await request.post("/api/notes/create", {
    headers: aliceAuth,
    data: {
      text: "これ見て",
      visibility: "direct",
      recipient_actor_ids: [bob.actorId],
      quote_of_id: publicNote.id,
    },
  });
  expect(dmRes.ok(), await dmRes.text()).toBeTruthy();
  const dm = await dmRes.json();

  const messagesRes = await request.get(`/api/dm/sessions/${dm.id}/messages`, {
    headers: { Authorization: `Bearer ${bob.token}` },
  });
  expect(messagesRes.ok(), await messagesRes.text()).toBeTruthy();
  const messages = await messagesRes.json();
  const message = messages.find((m: { id: string }) => m.id === dm.id);
  expect(message, "DMがメッセージ一覧に出ない").toBeTruthy();
  expect(message.quote?.id).toBe(publicNote.id);
  expect(message.recipients?.length).toBeGreaterThan(0);
});
