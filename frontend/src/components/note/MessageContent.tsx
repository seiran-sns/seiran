import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Note } from "../../api/client";
import EmojiText from "./EmojiText";
import ContentWarningText from "./ContentWarningText";
import RichHtml from "./RichHtml";
import RichText from "./RichText";
import NoteAttachments from "./NoteAttachments";
import LinkCard from "./LinkCard";
import TwemojiEmoji from "../common/TwemojiEmoji";
import { QuoteCard } from "./NoteCard";
import EditedMark from "./EditedMark";
import { useEditedNote } from "../../stores/noteEditStore";
import styles from "./MessageContent.module.css";

/** メッセージ画面（DM）のメッセージ本文表示。NoteCardの本文表示ロジック（CW開閉・本文・
 * 添付・リンクカード・アンケート・引用）のうち、投稿者ヘッダー等メッセージバブルに
 * 不要な部分を除いた軽量版。アンケートは結果表示のみで投票はできない
 * （`QuoteCard`の引用先アンケート表示と同じ扱い）。 */
export default function MessageContent({ note: rawNote }: { note: Note }) {
  const note = useEditedNote(rawNote);
  const { t } = useTranslation();
  const [showContent, setShowContent] = useState(!note.contentWarning);

  return (
    <>
      {note.contentWarning && (
        <div className={styles.contentWarningWrap}>
          <span>
            <TwemojiEmoji emoji="⚠️" /> <ContentWarningText note={note} />
          </span>
          <button type="button" onClick={() => setShowContent((shown) => !shown)}>
            {showContent ? t("home:noteCard.hideContent") : t("home:noteCard.showContent")}
          </button>
        </div>
      )}
      {showContent && (
        <>
          {(note.text || note.editedAt) && (
            <p className={styles.body}>
              {note.contentHtml ? (
                <RichHtml html={note.contentHtml} emojis={note.emojis} trailing={<EditedMark note={note} />} />
              ) : (
                <>
                  <RichText text={note.text} emojis={note.emojis} />
                  <EditedMark note={note} />
                </>
              )}
            </p>
          )}
          <NoteAttachments attachments={note.attachments} />
          {note.linkCards.map((card) => (
            <LinkCard key={card.url} card={card} indent={false} />
          ))}
          {note.poll && (
            <div className={styles.poll}>
              {note.poll.options.map((option) => (
                <div className={styles.pollOption} key={option.name}>
                  <span>
                    <EmojiText text={option.name} emojis={note.emojis} />
                  </span>
                  <span>{t("home:noteCard.votes", { count: option.votes })}</span>
                </div>
              ))}
            </div>
          )}
          {note.quote && <QuoteCard note={note.quote} />}
        </>
      )}
    </>
  );
}
