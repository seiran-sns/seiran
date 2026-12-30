import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { useNavigate, useSearchParams } from "react-router-dom";
import { api, getErrorMessage, Note } from "../api/client";
import AppShell from "../components/layout/AppShell";
import PostComposer from "../components/note/PostComposer";
import { useToast } from "../contexts/ToastContext";
import { parseShareParams, type ShareReference } from "../lib/shareForm";
import styles from "./SharePage.module.css";

async function loadReference(ref: ShareReference | null): Promise<Note | undefined> {
  if (!ref) return undefined;
  if ("id" in ref) return api.notes.get(ref.id);
  const { path, kind } = await api.openTarget(ref.uri);
  return kind === "post" ? api.notes.get(path.slice("/notes/".length)) : undefined;
}

/**
 * 共有フォーム（`/share?text=…`）。外部のサイト・アプリのリンクが指定した内容を入れて投稿欄を開く。
 * 送信は必ず利用者がボタンを押して行う。
 */
export default function SharePage() {
  const { t } = useTranslation();
  const { showError } = useToast();
  const navigate = useNavigate();
  const [searchParams] = useSearchParams();
  const query = searchParams.toString();
  // 返信先・引用元が揃ってから投稿欄を出す（投稿欄は初期内容をマウント時に一度だけ読む）。
  const [targets, setTargets] = useState<{ reply?: Note; quote?: Note } | null>(null);
  const [done, setDone] = useState<"posted" | "scheduled" | null>(null);

  useEffect(() => {
    let cancelled = false;
    setTargets(null);
    setDone(null);
    const { reply, quote } = parseShareParams(new URLSearchParams(query));
    Promise.all([loadReference(reply), loadReference(quote)])
      .then(([replyNote, quoteNote]) => {
        if (!cancelled) setTargets({ reply: replyNote, quote: quoteNote });
      })
      .catch((e) => {
        if (cancelled) return;
        // 返信先・引用元が取れなくても、本文は投稿できるようにする。
        showError(getErrorMessage(e));
        setTargets({});
      });
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [query]);

  function handleClose() {
    // リンクから開かれたタブは閉じる。ブラウザがスクリプトから閉じるのを許さないタブでは
    // 何も起きないので、少し待ってホームへ移る。
    window.close();
    window.setTimeout(() => navigate("/", { replace: true }), 100);
  }

  const center = (
    <div className={styles.wrap}>
      {done ? (
        <div className={styles.done}>
          <p role="status">
            {t(done === "posted" ? "home:sharePage.posted" : "home:postComposer.schedule.saved")}
          </p>
          <button type="button" className={styles.closeBtn} onClick={handleClose}>
            {t("common:close")}
          </button>
        </div>
      ) : (
        targets && (
          <PostComposer
            key={query}
            autoFocus
            sharedContent={parseShareParams(searchParams).content}
            replyTo={targets.reply}
            quoteTo={targets.quote}
            onPosted={() => setDone("posted")}
            onScheduled={() => setDone("scheduled")}
          />
        )
      )}
    </div>
  );

  return <AppShell center={center} />;
}
