import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { api, ReactionSummary, getErrorMessage } from "../../api/client";
import { formatCount } from "../../lib/format";
import { RedraftBlockReason } from "../../lib/redraft";
import { useAuth } from "../../contexts/AuthContext";
import { useHiddenGuides } from "../../hooks/useHiddenGuides";
import { useToast } from "../../contexts/ToastContext";
import { useFitCount } from "../../hooks/useFitCount";
import { useQuickReactions } from "../../hooks/useQuickReactions";
import { isSameReaction, QUICK_REACTION_HEART } from "../../lib/quickReactions";
import ActionsMenu, { ActionsMenuItem } from "../common/ActionsMenu";
import Modal from "../common/Modal";
import NoteEditModal from "./NoteEditModal";
import ReactionChips from "./ReactionChips";
import { QuickHeartButton, QuickReactionPopup } from "./QuickReactionButtons";
import ReactionPicker from "./ReactionPicker";
import ReportModal from "../report/ReportModal";
import UiIcon from "../common/UiIcon";
import styles from "./NoteCard.module.css";

/** 「削除して編集再投稿」メニュー項目まわりの入力（自分の通常ポストのときだけ渡す）。 */
export interface RedraftActionProps {
  /** `null`なら選べる。それ以外は項目を不活性にして理由をツールチップで示す
   * （`"checking"`は返信元・引用元の存在を確認している間）。 */
  blockReason: RedraftBlockReason | "checking" | null;
  /** ケバブメニューを開いたとき。返信元・引用元の存在確認を始める。 */
  onMenuOpen: () => void;
  /** 投票済みの人数（アンケート付きのとき。再投稿で失われる）。 */
  pollVoters: number;
  /** 再投稿先の下書きに作成中の内容があり、置き換わるか。 */
  overwritesDraft: () => boolean;
  onRedraft: () => void;
}

/** 「編集」メニュー項目まわりの入力（自分の投稿のときだけ渡す）。 */
export interface EditActionProps {
  /** `now`の時点で編集できるか。 */
  canEdit: (now: number) => boolean;
  federateToBsky?: boolean;
}

interface NoteCardActionsProps {
  noteId: string;
  subjectActorId: string;
  subjectLabel: string;
  replyCount: number;
  quoteCount: number;
  repostCount: number;
  /** 表示用のリアクション集計（リポストラッパー越しならラッパー宛ての分も合算済み）。 */
  reactions: ReactionSummary[];
  /** リポストラッパー越しに表示しているときのラッパーID（リアクションした人一覧の取得に使う）。 */
  viaRepostId?: string;
  reactionPending: boolean;
  onToggleReaction: (emoji: string) => void;
  onReply: (e?: React.MouseEvent) => void;
  onQuote: (e?: React.MouseEvent) => void;
  isPrivateQuoteTarget?: boolean;
  /** Bsky threadgateにより閲覧中ユーザーが返信できないか。 */
  isGateReplyBlocked?: boolean;
  /** Bsky postgateにより閲覧中ユーザーが引用できないか（可視性由来の isPrivateQuoteTarget とは別）。 */
  isGateQuoteBlocked?: boolean;
  reposted: boolean;
  reposting: boolean;
  unreposting: boolean;
  /** 同じポストの再リポストを止めている間（`lib/interactionCooldown.ts`）。取り消しは止めない。 */
  repostCoolingDown?: boolean;
  isPrivateRepostTarget: boolean;
  onRepost: (e?: React.MouseEvent) => void;
  isSelf: boolean;
  pinned: boolean;
  pinning: boolean;
  onTogglePin: (e?: React.MouseEvent) => void;
  deleting: boolean;
  onDelete: () => void;
  redraft?: RedraftActionProps;
  edit?: EditActionProps;
  /** リアクションチップにアバター分のインデントを付けるか（`ReactionChips`の`indent`をそのまま透過）。 */
  indent?: boolean;
  /** 管理者権限で公開範囲外の投稿を表示しているとき。本来見えない投稿なので、返信・引用・
   * リポスト・リアクションを全て無効にする（サーバーも`NOTE_NOT_FOUND`で拒否する）。 */
  locked?: boolean;
}

/**
 * 投稿カード下部のリアクションチップ＋アクションボタン群（返信/リポスト/リアクション/
 * クイックリアクション）＋
 * ケバブメニュー（返信/リポスト/リアクション/ピン留め/削除）。ピン留め・削除はメニューのみに
 * ある（自分の投稿のみ表示）。
 */
export default function NoteCardActions({
  noteId,
  subjectActorId,
  subjectLabel,
  replyCount,
  quoteCount,
  repostCount,
  reactions,
  viaRepostId,
  reactionPending,
  onToggleReaction,
  onReply,
  onQuote,
  isPrivateQuoteTarget = false,
  isGateReplyBlocked = false,
  isGateQuoteBlocked = false,
  reposted,
  reposting,
  unreposting,
  repostCoolingDown = false,
  isPrivateRepostTarget,
  onRepost,
  isSelf,
  pinned,
  pinning,
  onTogglePin,
  deleting,
  onDelete,
  redraft,
  edit,
  indent = true,
  locked = false,
}: NoteCardActionsProps) {
  const { t } = useTranslation();
  const { showError } = useToast();
  const { isGuideHidden, setGuideHidden } = useHiddenGuides();
  const [redraftConfirmOpen, setRedraftConfirmOpen] = useState(false);
  const [dontShowRedraftGuide, setDontShowRedraftGuide] = useState(false);
  const [reactionPickerOpen, setReactionPickerOpen] = useState(false);
  const [deleteConfirmOpen, setDeleteConfirmOpen] = useState(false);
  const [reportOpen, setReportOpen] = useState(false);
  // 編集できるのは投稿から数分だけなので、メニューを開くたびに確かめ直す。
  const [menuOpenedAt, setMenuOpenedAt] = useState(() => Date.now());
  const [editSource, setEditSource] = useState<string | null>(null);
  const replyDisabled = locked || isGateReplyBlocked;
  const quoteDisabled = locked || isPrivateQuoteTarget || isGateQuoteBlocked;
  const repostDisabled =
    locked || reposting || unreposting || ((isPrivateRepostTarget || repostCoolingDown) && !reposted);
  const reactionDisabled = locked || reactionPending;
  const totalReactionCount = reactions.reduce((sum, r) => sum + r.count, 0);
  const myReaction = reactions.find((r) => r.reactedByMe);
  const { user } = useAuth();
  const quickReactions = useQuickReactions();
  // 設定画面「表示」で消せる。この項目を返さない版のサーバーでは従来どおり出す。
  // 絵文字リアクションを使わない設定（設定画面「表示」）では、付いたリアクション・リアクション
  // ピッカー・ワンタッチリアクションバーを出さず、❤️だけで反応する。リアクション数は❤️に出す。
  const useEmojiReactions = user?.use_emoji_reactions ?? true;
  const showQuickReactions = useEmojiReactions && (user?.show_quick_reactions ?? true);
  const heartActive =
    myReaction !== undefined &&
    (!useEmojiReactions || isSameReaction(QUICK_REACTION_HEART, myReaction.emoji));
  const actionsRef = useRef<HTMLDivElement>(null);
  // ❤️ボタンは幅が足りなければ隠し、ケバブメニューのボタンを行からはみ出させない
  // （メニューにしか無い操作があるため）。
  const heartVisible = useFitCount(actionsRef, [QUICK_REACTION_HEART]) > 0;
  const hasLoss =
    replyCount > 0 ||
    quoteCount > 0 ||
    repostCount > 0 ||
    totalReactionCount > 0 ||
    (redraft?.pollVoters ?? 0) > 0 ||
    pinned;

  async function openEditor() {
    try {
      setEditSource(await api.notes.editSource(noteId));
    } catch (err) {
      showError(getErrorMessage(err));
    }
  }

  function confirmDelete() {
    setDeleteConfirmOpen(false);
    onDelete();
  }

  function requestRedraft() {
    if (!redraft) return;
    // 下書きが置き換わるときは、ガイドを非表示にしていても確認する（作成中の内容が失われる）。
    if (isGuideHidden("redraft_note") && !redraft.overwritesDraft()) {
      redraft.onRedraft();
      return;
    }
    setDontShowRedraftGuide(false);
    setRedraftConfirmOpen(true);
  }

  async function confirmRedraft() {
    setRedraftConfirmOpen(false);
    if (dontShowRedraftGuide) {
      try {
        await setGuideHidden("redraft_note", true);
      } catch (err) {
        showError(getErrorMessage(err));
      }
    }
    redraft?.onRedraft();
  }

  const menuItems: ActionsMenuItem[] = [
    {
      key: "reply",
      label: `💬 ${t("home:noteCard.replyButton")}`,
      onClick: () => onReply(),
      disabled: replyDisabled,
    },
    {
      key: "quote",
      label: `❝ ${t("home:noteCard.quoteButton")}`,
      onClick: () => onQuote(),
      disabled: quoteDisabled,
    },
    {
      key: "repost",
      label: `🔁 ${reposted ? t("home:noteCard.unrepostTitle") : t("home:noteCard.repostTitle")}`,
      onClick: () => onRepost(),
      disabled: repostDisabled,
    },
    // ❤️ボタンは幅が足りないと隠れるので、メニューからも反応できるようにする。
    useEmojiReactions
      ? {
          key: "reaction",
          label: `🙂 ${t("home:reactionPicker.addReactionButton")}`,
          onClick: () => setReactionPickerOpen(true),
          disabled: reactionDisabled,
        }
      : {
          key: "reaction",
          label: `${QUICK_REACTION_HEART} ${t(heartActive ? "home:noteCard.unlikeButton" : "home:noteCard.likeButton")}`,
          onClick: () =>
            onToggleReaction(heartActive && myReaction ? myReaction.emoji : QUICK_REACTION_HEART),
          disabled: reactionDisabled,
        },
  ];
  if (isSelf) {
    menuItems.push({
      key: "pin",
      label: `📌 ${pinned ? t("home:noteCard.unpinTitle") : t("home:noteCard.pinTitle")}`,
      onClick: () => onTogglePin(),
      disabled: pinning,
    });
    if (edit?.canEdit(menuOpenedAt)) {
      menuItems.push({
        key: "edit",
        label: `📝 ${t("home:noteCard.editButton")}`,
        onClick: () => void openEditor(),
        disabled: deleting,
      });
    }
    if (redraft) {
      menuItems.push({
        key: "redraft",
        label: `✏️ ${t("home:noteCard.redraftButton")}`,
        onClick: requestRedraft,
        disabled: deleting || redraft.blockReason !== null,
        title: redraft.blockReason
          ? t(`home:noteCard.redraftBlocked.${redraft.blockReason}`)
          : undefined,
      });
    }
    menuItems.push({
      key: "delete",
      label: `🗑️ ${t("common:delete")}`,
      onClick: () => setDeleteConfirmOpen(true),
      disabled: deleting,
      danger: true,
    });
  }
  if (!isSelf) {
    menuItems.push({
      key: "report",
      label: `⚠️ ${t("home:noteCard.reportButton")}`,
      onClick: () => setReportOpen(true),
      danger: true,
    });
  }

  return (
    <>
      {useEmojiReactions && (
        <ReactionChips
          noteId={noteId}
          viaRepostId={viaRepostId}
          reactions={reactions}
          onToggle={onToggleReaction}
          disabled={reactionDisabled}
          indent={indent}
        />
      )}

      <div className={styles.actionsArea}>
        <div className={styles.actions} ref={actionsRef}>
          <button
            className={styles.actionBtn}
            onClick={onReply}
            disabled={replyDisabled}
            title={
              isGateReplyBlocked
                ? t("home:noteCard.replyGateDisabledTitle")
                : t("home:noteCard.replyButton")
            }
          >
            <UiIcon emoji="💬" />{" "}
            {replyCount > 0 && (
              <span className={styles.actionCount}>{formatCount(replyCount)}</span>
            )}
          </button>
          <button
            className={styles.actionBtn}
            onClick={onQuote}
            disabled={quoteDisabled}
            title={
              isPrivateQuoteTarget
                ? t("home:noteCard.quoteDisabledTitle")
                : isGateQuoteBlocked
                  ? t("home:noteCard.quoteGateDisabledTitle")
                  : t("home:noteCard.quoteButton")
            }
          >
            ❝{" "}
            {quoteCount > 0 && (
              <span className={styles.actionCount}>{formatCount(quoteCount)}</span>
            )}
          </button>
          <button
            className={`${styles.actionBtn} ${reposted ? styles.actionBtnActive : ""}`}
            onClick={onRepost}
            disabled={repostDisabled}
            title={
              isPrivateRepostTarget
                ? t("home:noteCard.repostDisabledTitle")
                : reposted
                  ? t("home:noteCard.unrepostTitle")
                  : repostCoolingDown
                    ? t("home:noteCard.repostCooldownTitle")
                    : t("home:noteCard.repostTitle")
            }
          >
            <UiIcon emoji="🔁" />{" "}
            {repostCount > 0 && (
              <span className={styles.actionCount}>{formatCount(repostCount)}</span>
            )}
          </button>
          {useEmojiReactions && (
            <ReactionPicker
              onPick={onToggleReaction}
              disabled={reactionDisabled}
              open={reactionPickerOpen}
              onOpenChange={setReactionPickerOpen}
              count={totalReactionCount}
              active={myReaction !== undefined}
            />
          )}
          <QuickHeartButton
            myReactionEmoji={myReaction?.emoji}
            disabled={reactionDisabled}
            hidden={!heartVisible}
            heartOnly={!useEmojiReactions}
            count={totalReactionCount}
            onToggleReaction={onToggleReaction}
          />
          <ActionsMenu
            items={menuItems}
            triggerTitle={t("home:noteCard.menuTitle")}
            triggerClassName={styles.actionBtn}
            onOpen={() => {
              setMenuOpenedAt(Date.now());
              redraft?.onMenuOpen();
            }}
          />
        </div>
        {showQuickReactions && (
          <QuickReactionPopup
            reactions={quickReactions}
            anchorRef={actionsRef}
            myReactionEmoji={myReaction?.emoji}
            disabled={reactionDisabled}
            onToggleReaction={onToggleReaction}
          />
        )}
      </div>

      <Modal
        open={deleteConfirmOpen}
        onClose={() => setDeleteConfirmOpen(false)}
        title={t("home:noteCard.deleteConfirmModal.title")}
      >
        <p className={styles.modalText}>
          {t("home:noteCard.deleteConfirmModal.body")}
        </p>
        <div className={styles.modalActions}>
          <button
            className={styles.modalPrimaryDanger}
            onClick={confirmDelete}
            disabled={deleting}
          >
            {t("home:noteCard.deleteConfirmModal.confirmButton")}
          </button>
          <button
            className={styles.modalSecondary}
            onClick={() => setDeleteConfirmOpen(false)}
          >
            {t("common:cancel")}
          </button>
        </div>
      </Modal>
      {redraft && (
        <Modal
          open={redraftConfirmOpen}
          onClose={() => setRedraftConfirmOpen(false)}
          title={t("home:noteCard.redraftConfirmModal.title")}
        >
          <p className={styles.modalText}>{t("home:noteCard.redraftConfirmModal.body")}</p>
          {hasLoss ? (
            <>
              <p className={styles.modalText}>{t("home:noteCard.redraftConfirmModal.lossIntro")}</p>
              <ul className={styles.redraftLossList}>
                {replyCount > 0 && (
                  <li>{t("home:noteCard.redraftConfirmModal.lossReplies", { count: replyCount })}</li>
                )}
                {quoteCount > 0 && (
                  <li>{t("home:noteCard.redraftConfirmModal.lossQuotes", { count: quoteCount })}</li>
                )}
                {repostCount > 0 && (
                  <li>{t("home:noteCard.redraftConfirmModal.lossReposts", { count: repostCount })}</li>
                )}
                {totalReactionCount > 0 && (
                  <li>
                    {t("home:noteCard.redraftConfirmModal.lossReactions", {
                      count: totalReactionCount,
                    })}
                  </li>
                )}
                {redraft.pollVoters > 0 && (
                  <li>
                    {t("home:noteCard.redraftConfirmModal.lossPollVotes", {
                      count: redraft.pollVoters,
                    })}
                  </li>
                )}
                {pinned && <li>{t("home:noteCard.redraftConfirmModal.lossPinned")}</li>}
              </ul>
            </>
          ) : (
            <p className={styles.modalText}>{t("home:noteCard.redraftConfirmModal.lossNone")}</p>
          )}
          {redraft.overwritesDraft() ? (
            <p className={styles.modalText}>
              {t("home:noteCard.redraftConfirmModal.overwritesDraft")}
            </p>
          ) : (
            <label className={styles.redraftDontShow}>
              <input
                type="checkbox"
                checked={dontShowRedraftGuide}
                onChange={(e) => setDontShowRedraftGuide(e.target.checked)}
              />
              {t("home:noteCard.redraftConfirmModal.dontShowAgain")}
            </label>
          )}
          <div className={styles.modalActions}>
            <button
              className={styles.modalPrimaryDanger}
              onClick={confirmRedraft}
              disabled={deleting}
            >
              {t("home:noteCard.redraftConfirmModal.confirmButton")}
            </button>
            <button
              className={styles.modalSecondary}
              onClick={() => setRedraftConfirmOpen(false)}
            >
              {t("common:cancel")}
            </button>
          </div>
        </Modal>
      )}
      {editSource !== null && (
        <NoteEditModal
          noteId={noteId}
          source={editSource}
          federateToBsky={edit?.federateToBsky}
          onClose={() => setEditSource(null)}
        />
      )}
      <ReportModal
        open={reportOpen}
        onClose={() => setReportOpen(false)}
        subjectType="post"
        subjectActorId={subjectActorId}
        subjectPostId={noteId}
        subjectLabel={subjectLabel}
      />
    </>
  );
}
