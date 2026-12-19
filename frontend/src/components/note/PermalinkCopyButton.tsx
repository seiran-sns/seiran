import { useTranslation } from "react-i18next";
import { useToast } from "../../contexts/ToastContext";
import styles from "./NoteCard.module.css";

/**
 * 投稿日付の直後に置く、ポストのパーマリンク（このサーバーの `/notes/:id`）をクリップボードへ写すボタン。
 * PWA として開くと URL バーが無く、表示中の URL を手で写せないため、どの画面のカードにも出す。
 */
export default function PermalinkCopyButton({ noteId }: { noteId: string }) {
  const { t } = useTranslation();
  const { showSuccess, showError } = useToast();
  const label = t("home:noteCard.copyPermalink");

  const copy = async (e: React.MouseEvent) => {
    // カード自体のクリック（詳細への遷移）に伝えない。
    e.stopPropagation();
    const url = new URL(`/notes/${noteId}`, window.location.origin).href;
    try {
      await navigator.clipboard.writeText(url);
      showSuccess(t("home:noteCard.permalinkCopied"));
    } catch {
      showError(t("home:noteCard.permalinkCopyFailed"));
    }
  };

  return (
    <button
      type="button"
      className={styles.permalinkCopy}
      onClick={copy}
      title={label}
      aria-label={label}
    >
      {/* 「コピー」の定番の図案（紙2枚の重なり）。対応する絵文字が無いため、低コントラストモードに
          関わらず currentColor の線画で描く。 */}
      <svg
        className={styles.permalinkCopyIcon}
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        strokeWidth={1.8}
        strokeLinecap="round"
        strokeLinejoin="round"
        aria-hidden="true"
      >
        <rect x="8.5" y="8.5" width="12" height="12" rx="2" />
        <path d="M15.5 8.5V5.5a2 2 0 0 0-2-2h-8a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h3" />
      </svg>
    </button>
  );
}
