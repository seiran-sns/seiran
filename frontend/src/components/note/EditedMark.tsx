import { useState } from "react";
import { useTranslation } from "react-i18next";
import { api, getErrorMessage, Note } from "../../api/client";
import { formatDate } from "../../lib/format";
import Modal from "../common/Modal";
import TwemojiEmoji from "../common/TwemojiEmoji";
import ContentWarningText from "./ContentWarningText";
import EmojiText from "./EmojiText";
import HiddenPostGate from "./HiddenPostGate";
import NoteAttachments from "./NoteAttachments";
import { QuoteCard } from "./NoteCard";
import RichHtml from "./RichHtml";
import RichText from "./RichText";
import styles from "./EditedMark.module.css";

/** 本文の末尾に続けて置く「編集済み」ボタン。押すと編集履歴を開く。編集されていないノートでは
 * 何も出さない。 */
export default function EditedMark({ note }: { note: Note }) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const [versions, setVersions] = useState<Note[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  if (!note.editedAt) return null;

  async function show() {
    setOpen(true);
    setError(null);
    try {
      setVersions(await api.notes.versions(note.id));
    } catch (e) {
      setError(getErrorMessage(e));
    }
  }

  return (
    // モーダルは body 直下に描画されるが、React のイベントはカードへ伝わる（カードのクリックで
    // 詳細画面へ移動してしまう）ので、ここで止める。
    <span onClick={(e) => e.stopPropagation()}>
      {note.text && " "}
      <button
        type="button"
        className={styles.mark}
        title={t("home:noteCard.editedAt", { date: formatDate(note.editedAt) })}
        onClick={() => void show()}
      >
        {t("home:noteCard.edited")}
      </button>
      <Modal open={open} onClose={() => setOpen(false)} title={t("home:noteCard.editHistoryTitle")}>
        {error && <p>{error}</p>}
        {!error && !versions && <p>{t("common:loading")}</p>}
        {!error && versions && (
          <>
            {versions.map((version, index) => (
              <Version key={version.editedAt ?? "original"} version={version} current={index === 0} />
            ))}
            {versions.length === 1 && (
              <p className={styles.unavailable}>{t("home:noteCard.editHistoryUnavailable")}</p>
            )}
          </>
        )}
      </Modal>
    </span>
  );
}

function Version({ version, current }: { version: Note; current: boolean }) {
  const { t } = useTranslation();
  return (
    <section className={styles.version}>
      <div className={styles.versionHeader}>
        <strong>
          {current
            ? t("home:noteCard.editHistoryCurrent")
            : version.editedAt
              ? t("home:noteCard.editHistoryPrevious")
              : t("home:noteCard.editHistoryOriginal")}
        </strong>
        <time>{formatDate(version.editedAt ?? version.createdAt)}</time>
      </div>
      {version.contentWarning && (
        <p className={styles.body}>
          <TwemojiEmoji emoji="⚠️" /> <ContentWarningText note={version} />
        </p>
      )}
      <div className={styles.body}>
        {version.contentHtml ? (
          <RichHtml html={version.contentHtml} emojis={version.emojis} />
        ) : (
          <RichText text={version.text} emojis={version.emojis} />
        )}
      </div>
      <NoteAttachments attachments={version.attachments} />
      {version.poll && (
        <ul className={styles.poll}>
          {version.poll.options.map((option) => (
            <li key={option.name}>
              <EmojiText text={option.name} emojis={version.emojis} />
            </li>
          ))}
        </ul>
      )}
      {version.quote ? (
        <HiddenPostGate post={version.quote}>
          <QuoteCard note={version.quote} />
        </HiddenPostGate>
      ) : (
        (version.quoteId || version.quoteStatus) && (
          <p className={styles.unavailable}>{t("home:noteCard.editHistoryQuoteUnavailable")}</p>
        )
      )}
    </section>
  );
}
