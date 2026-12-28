import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Note, ReactionActor } from "../../api/client";
import { fetchReactionActors, mergeRepostReactions } from "../../lib/repostReactions";
import RemoteImg from "../common/RemoteImg";
import UserItem from "../common/UserItem";
import EmojiContextMenu from "../note/EmojiContextMenu";
import { parseReactionContent } from "../../lib/customEmojis";
import TwemojiEmoji from "../common/TwemojiEmoji";
import panel from "../common/Panel.module.css";
import styles from "./ReactionListPanel.module.css";

interface ReactionListPanelProps {
  note: Note;
  /** リポストラッパーの詳細ページで元ポスト（`note`）を表示しているときのラッパー自身。
   * ラッパー宛てのリアクションも合算して一覧する（`mergeRepostReactions` 参照）。 */
  viaRepost?: Note;
}

type ActorsState = ReactionActor[] | "loading" | "error";

/** ポスト詳細右ペインの「リアクション」タブ（#226）: 全リアクション×付けたユーザー一覧を
 * 絵文字ごとにグループ化して表示する（`ReactionChips`のホバーポップオーバーと異なり、
 * ホバー不要で全件を常時展開表示する）。 */
export default function ReactionListPanel({ note, viaRepost }: ReactionListPanelProps) {
  const { t } = useTranslation();
  const reactions = mergeRepostReactions(note.reactions ?? [], viaRepost?.reactions ?? []);
  const viaRepostId = viaRepost?.id;
  const [actorsByEmoji, setActorsByEmoji] = useState<Record<string, ActorsState>>({});

  useEffect(() => {
    let cancelled = false;
    const initial: Record<string, ActorsState> = {};
    for (const r of reactions) initial[r.emoji] = "loading";
    setActorsByEmoji(initial);

    reactions.forEach((r) => {
      fetchReactionActors(note.id, viaRepostId, r.emoji)
        .then((actors) => {
          if (!cancelled) setActorsByEmoji((prev) => ({ ...prev, [r.emoji]: actors }));
        })
        .catch(() => {
          if (!cancelled) setActorsByEmoji((prev) => ({ ...prev, [r.emoji]: "error" }));
        });
    });
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [note.id, viaRepostId, reactions.map((r) => r.emoji).join(",")]);

  if (reactions.length === 0) {
    return (
      <div className={panel.placeholder}>
        <TwemojiEmoji emoji="😀" className={panel.placeholderIcon} />
        {t("home:noteDetailPage.noReactions")}
      </div>
    );
  }

  return (
    <div>
      {reactions.map((r) => {
        const parsed = parseReactionContent(r.emoji);
        const shortcode = parsed?.shortcode ?? null;
        const actors = actorsByEmoji[r.emoji];
        return (
          <div key={r.emoji} className={styles.group}>
            <div className={styles.groupHeader}>
              {r.emojiUrl && shortcode ? (
                <EmojiContextMenu shortcode={shortcode} imageUrl={r.emojiUrl} host={parsed?.host}>
                  <RemoteImg className={styles.emojiImg} src={r.emojiUrl} alt={r.emoji} loading="lazy" data-emoji="" />
                </EmojiContextMenu>
              ) : r.emojiUrl ? (
                <RemoteImg className={styles.emojiImg} src={r.emojiUrl} alt={r.emoji} loading="lazy" data-emoji="" />
              ) : (
                <TwemojiEmoji emoji={r.emoji} className={styles.emojiImg} />
              )}
              <span className={styles.count}>{r.count}</span>
            </div>
            {actors === "loading" && <p className={panel.message}>{t("common:loading")}</p>}
            {actors === "error" && (
              <p className={panel.message}>{t("home:reactionChips.actorsFetchFailed")}</p>
            )}
            {Array.isArray(actors) && (
              <ul className={styles.actorList}>
                {actors.map((a) => (
                  <li key={a.id} className={styles.actorRow}>
                    <UserItem avatarUrl={a.avatarUrl} username={a.username} displayName={a.displayName} emojis={a.emojis} avatarSize={24} />
                  </li>
                ))}
              </ul>
            )}
          </div>
        );
      })}
    </div>
  );
}
