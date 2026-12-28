import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { api, RemoteEmoji, getErrorMessage } from "../../api/client";
import { useCursorPagination } from "../../hooks/useCursorPagination";
import { useInfiniteScrollSentinel } from "../../hooks/useInfiniteScrollSentinel";
import RemoteImg from "../common/RemoteImg";
import TwemojiText from "../common/TwemojiText";
import EmojiImportDialog from "./EmojiImportDialog";
import panel from "../common/Panel.module.css";
import styles from "../../pages/Admin.module.css";

const REMOTE_PAGE_SIZE = 100;

/** 絵文字管理の「リモート」: 受信で見つけたリモート絵文字（#73）の検索とインポート。 */
export default function RemoteEmojisTab({ onImported }: { onImported: () => void }) {
  const { t } = useTranslation();
  const [remoteLoading, setRemoteLoading] = useState(false);
  const [remoteError, setRemoteError] = useState("");
  const [remoteKeyword, setRemoteKeyword] = useState("");
  // 入力をデバウンスした、いま一覧に適用しているキーワード。
  const [appliedKeyword, setAppliedKeyword] = useState("");
  const fetchRemotePage = useCallback(
    (cursor: string) => {
      const [lastSeenAt, id] = cursor.split("|");
      return api.admin.listRemoteEmojis({
        keyword: appliedKeyword,
        until: { lastSeenAt, id },
        limit: REMOTE_PAGE_SIZE,
      });
    },
    [appliedKeyword]
  );
  const {
    items: remoteEmojis,
    setItems: setRemoteEmojis,
    hasMore: remoteHasMore,
    setHasMore: setRemoteHasMore,
    loadingMore: remoteLoadingMore,
    loadMore: loadMoreRemote,
  } = useCursorPagination<RemoteEmoji>(
    fetchRemotePage,
    (em) => `${em.lastSeenAt}|${em.id}`,
    REMOTE_PAGE_SIZE,
    (e) => setRemoteError(getErrorMessage(e)),
    undefined,
    appliedKeyword
  );
  const remoteSentinelRef = useInfiniteScrollSentinel<HTMLDivElement>(loadMoreRemote, remoteHasMore);
  const [importTarget, setImportTarget] = useState<RemoteEmoji | null>(null);

  useEffect(() => {
    const timer = setTimeout(() => setAppliedKeyword(remoteKeyword.trim()), 300);
    return () => clearTimeout(timer);
  }, [remoteKeyword]);

  // 開いたとき、およびキーワードが変わったときに先頭から取り直す。
  // 前の取得は中断する（遅れて届いた古い検索結果で一覧を上書きしないため）。
  useEffect(() => {
    const controller = new AbortController();
    setRemoteLoading(true);
    setRemoteError("");
    api.admin
      .listRemoteEmojis({ keyword: appliedKeyword, limit: REMOTE_PAGE_SIZE }, controller.signal)
      .then((rows) => {
        if (controller.signal.aborted) return;
        setRemoteEmojis(rows);
        setRemoteHasMore(rows.length === REMOTE_PAGE_SIZE);
      })
      .catch((e) => {
        if (controller.signal.aborted) return;
        setRemoteEmojis([]);
        setRemoteHasMore(false);
        setRemoteError(getErrorMessage(e));
      })
      .finally(() => {
        if (!controller.signal.aborted) setRemoteLoading(false);
      });
    return () => controller.abort();
  }, [appliedKeyword, setRemoteEmojis, setRemoteHasMore]);

  return (
    <>
      {remoteError && <p className={styles.error}>{remoteError}</p>}
      <input
        className={styles.input}
        style={{ marginBottom: 12, width: "100%" }}
        value={remoteKeyword}
        onChange={(e) => setRemoteKeyword(e.target.value)}
        placeholder={t("admin:emojisPanel.searchPlaceholder")}
      />
      <div className={styles.card}>
        {remoteLoading ? (
          <p className={panel.message}>{t("common:loading")}</p>
        ) : remoteEmojis.length === 0 ? (
          <p className={panel.message}>{t("admin:emojisPanel.remoteEmptyMessage")}</p>
        ) : (
          remoteEmojis.map((em) => (
            <div key={em.id} className={styles.row}>
              <RemoteImg
                src={em.imageUrl}
                alt={em.shortcode}
                loading="lazy"
                style={{ height: 28, width: 28, objectFit: "contain" }}
              />
              <div className={styles.grow}>
                <div className={styles.primaryText}>:{em.shortcode}:</div>
                <div className={styles.subText}>{em.domain}</div>
                {em.tags.length > 0 && <div className={styles.subText}><TwemojiText text={`🏷 ${em.tags.join(" / ")}`} /></div>}
                {em.license && <div className={styles.subText}><TwemojiText text={`📄 ${em.license}`} /></div>}
              </div>
              <button className={styles.btn} onClick={() => setImportTarget(em)}>
                {t("admin:emojisPanel.remoteImportButton")}
              </button>
            </div>
          ))
        )}
      </div>
      {!remoteLoading && remoteEmojis.length > 0 && remoteHasMore && (
        <div ref={remoteSentinelRef} className={styles.sentinel}>
          {remoteLoadingMore ? t("common:loading") : ""}
        </div>
      )}
      {importTarget && (
        <EmojiImportDialog
          open
          onClose={() => setImportTarget(null)}
          shortcode={importTarget.shortcode}
          imageUrl={importTarget.imageUrl}
          sourceLabel={importTarget.domain}
          initialTags={importTarget.tags}
          initialLicense={importTarget.license}
          onImported={onImported}
        />
      )}
    </>
  );
}
