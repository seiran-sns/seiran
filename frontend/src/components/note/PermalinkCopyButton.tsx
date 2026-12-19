import { useTranslation } from "react-i18next";
import { useToast } from "../../contexts/ToastContext";
import UiIcon from "../common/UiIcon";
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
      <UiIcon emoji="🔗" />
    </button>
  );
}
