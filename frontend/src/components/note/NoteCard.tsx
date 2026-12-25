import { CSSProperties, useEffect, useRef, useState } from "react";
import { Link, useNavigate } from "react-router-dom";
import { useTranslation } from "react-i18next";
import { api, getErrorMessage, Note } from "../../api/client";
import {
  acct,
  deliveryBadges,
  formatDate,
  profilePath,
  profileQuery,
  protocolBadge,
  remoteServerBadgeInfo,
  visibilityBadge,
} from "../../lib/format";
import { useNoteCardActions } from "../../hooks/useNoteCardActions";
import { useFollowHoverSwitch } from "../../hooks/useFollowHoverSwitch";
import { useAuth } from "../../contexts/AuthContext";
import { useToast } from "../../contexts/ToastContext";
import { seedRelationshipIfAbsent } from "../../stores/userRelationshipStore";
import { setPollState, usePollState } from "../../stores/pollVoteStore";
import { useLinkCards } from "../../stores/linkCardStore";
import { useEditedNote } from "../../stores/noteEditStore";
import { canEditNote } from "../../lib/noteEdit";
import ReplyIndicator from "./ReplyIndicator";
import PendingReferenceIndicator from "./PendingReferenceIndicator";
import HiddenPostGate from "./HiddenPostGate";
import Avatar from "./Avatar";
import EditedMark from "./EditedMark";
import EmojiText from "./EmojiText";
import ContentWarningText from "./ContentWarningText";
import TwemojiEmoji from "../common/TwemojiEmoji";
import RichHtml from "./RichHtml";
import RichText from "./RichText";
import NoteAttachments from "./NoteAttachments";
import LinkCard from "./LinkCard";
import PollCountdown from "./PollCountdown";
import NoteCardActions from "./NoteCardActions";
import Modal from "../common/Modal";
import ReactionChips from "./ReactionChips";
import UserContextMenu from "./UserContextMenu";
import UserLinkTag from "./UserLinkTag";
import UserHoverPopover from "./UserHoverPopover";
import hoverPopoverStyles from "./UserHoverPopover.module.css";
import { UserRelationshipTarget } from "../../hooks/useUserRelationshipMenu";
import { useComposer } from "../../contexts/ComposerContext";
import blueskyLogo from "../../assets/bluesky-logo.svg";
import fediverseLogo from "../../assets/fediverse-logo.svg";
import RemoteImg from "../common/RemoteImg";
import styles from "./NoteCard.module.css";
import DisplayName from "../common/DisplayName";

interface NoteCardProps {
  note: Note;
  /** クリックでポスト詳細へ遷移させるか（デフォルト true）。 */
  linkToDetail?: boolean;
  /** 主役ポスト（ポスト詳細画面）用の大型表示（#43）。文字・アバターを拡大する。 */
  large?: boolean;
  /** 返信先ポスト（ポスト詳細画面のスレッド遡り表示）用の小型表示。文字・アバターを縮小する。
   * largeと同時指定はしない想定。 */
  small?: boolean;
  /** `#open_cw` 付きURLでの遷移時、CWを開いた状態で初期表示する（#229）。 */
  forceOpenCw?: boolean;
  /** 指定時、返信インジケータ（↩️ 返信）クリック時に詳細ページへ遷移する代わりにこれを呼ぶ
   * （スレッド遡り表示で、その場に返信先ポストをさらに積み上げるために使う）。 */
  onReplyIndicatorClick?: (replyId: string) => void;
  /** このノート自身がフォーカス対象（ポスト詳細画面で直接開いているポスト）であることを示す。
   * `true`の間は`note.authorSuspended`でもredactionしない（パーマリンク直アクセスは常に
   * 実データを見せる）。リポスト埋め込み（`effectiveRenote`）の内側では常にfalse扱いのまま
   * 伝播させない（リポストラッパー自身がフォーカス対象でも、埋め込まれた元ポストは
   * あくまで参照であるため）。タイムライン項目・引用元カード・返信先の積み上げ小カードでは
   * 常に省略（`false`）でよい。 */
  isMainSubject?: boolean;
  /** タイムラインで同じポストのリポストと重ねて表示する（`NoteList`・`lib/timelineGroups.ts`）。
   * リポスト元のポスト自体では rail と同じ高さを先頭に空け、本文の位置をリポストラッパーと
   * そろえる（揃えないと重ねたときに上端の帯の見え方がカードごとにずれる）。 */
  stacked?: boolean;
}

/** 引用元を1段だけ表示する共通カード。引用元の `quoteId` はバッジだけ表示し、
 * `quote.quote` を描画しないことで引用の引用を再帰させない。
 * `MessageContent`（メッセージ画面のDM本文表示）からも引用先カードとして使う。 */
export function QuoteCard({ note: rawNote }: { note: Note }) {
  const note = useEditedNote(rawNote);
  const { t } = useTranslation();
  const { user } = useAuth();
  // 絵文字リアクションを使わない設定では、付いたリアクションを出さない（`NoteCardActions` と同じ）。
  const useEmojiReactions = user?.use_emoji_reactions ?? true;
  const [showContent, setShowContent] = useState(!note.contentWarning);

  return (
    <section className={styles.quoteCard} onClick={(e) => e.stopPropagation()}>
      <div className={styles.quoteHeader}>
        <Link
          to={profilePath(note.user.username, note.user.domain)}
          className={styles.quoteUser}
        >
          <Avatar
            url={note.user.avatarUrl}
            name={note.user.displayName || note.user.username}
            size={30}
          />
          <span className={styles.quoteNames}>
            <strong>
              <DisplayName name={note.user.displayName} fallback={note.user.username} emojis={note.emojis} />
            </strong>
            <span>{acct(note)}</span>
          </span>
        </Link>
        <Link to={`/notes/${note.id}`} className={styles.time}>
          <time>{formatDate(note.createdAt)}</time>
        </Link>
      </div>

      <div className={styles.quoteRelations}>
        {note.replyId && <ReplyIndicator replyId={note.replyId} />}
        {note.quoteId && (
          <span className={styles.quoteBadge}>
            {t("home:noteCard.hasQuote")}
          </span>
        )}
      </div>

      {note.authorSuspended ? (
        <p className={styles.quoteBody}>{t("home:noteCard.suspendedAuthorReference")}</p>
      ) : (
        <>
          {note.contentWarning && (
            <div className={styles.quoteContentWarning}>
              <span>
                <TwemojiEmoji emoji="⚠️" /> <ContentWarningText note={note} />
              </span>
              <button
                type="button"
                onClick={() => setShowContent((shown) => !shown)}
              >
                {showContent
                  ? t("home:noteCard.hideContent")
                  : t("home:noteCard.showContent")}
              </button>
            </div>
          )}
          {showContent && (
            <>
              <p className={styles.quoteBody}>
                {note.contentHtml ? (
                  <RichHtml html={note.contentHtml} emojis={note.emojis} trailing={<EditedMark note={note} />} />
                ) : (
                  <>
                    <RichText text={note.text} emojis={note.emojis} />
                    <EditedMark note={note} />
                  </>
                )}
              </p>
              <NoteAttachments attachments={note.attachments} />
              {note.linkCards.map((card) => (
                <LinkCard key={card.url} card={card} indent={false} />
              ))}
              {note.poll && (
                <div className={styles.quotePoll}>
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
            </>
          )}
          {useEmojiReactions && (
            <div className={styles.quoteReactions}>
              <ReactionChips noteId={note.id} reactions={note.reactions} indent={false} />
            </div>
          )}
        </>
      )}
    </section>
  );
}

function PostContent({
  note: rawNote,
  linkToDetail,
  large = false,
  small = false,
  onUnreposted,
  onDeleted,
  forceOpenCw = false,
  onReplyIndicatorClick,
  isMainSubject = false,
  viaRepost,
}: {
  note: Note;
  linkToDetail: boolean;
  large?: boolean;
  small?: boolean;
  onUnreposted?: () => void;
  onDeleted?: () => void;
  forceOpenCw?: boolean;
  onReplyIndicatorClick?: (replyId: string) => void;
  isMainSubject?: boolean;
  /** リポストラッパー越しに表示しているときのラッパー自身（リアクションの合算に使う）。 */
  viaRepost?: Note;
}) {
  const { t } = useTranslation();
  const note = useEditedNote(rawNote);
  const redactSuspendedAuthor = Boolean(note.authorSuspended) && !isMainSubject;
  const { user: currentUser } = useAuth();
  const { showError } = useToast();
  const { openReply, openQuote } = useComposer();
  const navigate = useNavigate();
  const badge = protocolBadge(note.user.actorType);
  const delBadges = deliveryBadges(note);
  const visBadge = visibilityBadge(note);

  const {
    isSelf,
    isPrivateRepostTarget,
    isPrivateQuoteTarget,
    isGateReplyBlocked,
    isGateQuoteBlocked,
    displayReactions,
    reactionPending,
    toggleReaction,
    reposted,
    reposting,
    unreposting,
    repostCoolingDown,
    handleRepost,
    pinned,
    pinning,
    handleTogglePin,
    deleting,
    handleDelete,
    handleRedraft,
    redraftOverwritesDraft,
    redraftBlock,
    checkRedraftTargets,
  } = useNoteCardActions(note, onUnreposted, onDeleted, viaRepost);

  const targetKey = profileQuery(note.user.username, note.user.domain);

  const isAuthorSelf =
    isSelf ||
    (!!currentUser &&
      currentUser.username === note.user.username &&
      (!note.user.domain || note.user.domain === window.location.hostname));

  const authorTarget: UserRelationshipTarget = {
    username: note.user.username,
    domain: note.user.domain,
    actorId: String(note.user.id),
    reportLabel: `@${note.user.username}${note.user.domain ? `@${note.user.domain}` : ""}`,
  };

  // 本文の折りたたみ。CW付きの投稿と縦に長すぎる投稿は、同じ「全部表示」ボタン1つで開く
  // （開いたら長さによる折りたたみも同時に解除する。CWを開いた直後にもう一度「全部表示」を
  // 押させないため）。CW付きの間は本文を一切描画しない（一部でも見えるとCWの意味がない）。
  // 縦の長さは、本文・添付・リンクカード・投票・引用元をまとめた1ブロックの実測サイズを
  // ResizeObserverで見て、「幅の62.5%を超える高さ」なら折りたたむ（CSS側の
  // aspect-ratio: 8/5と合わせる）。overflow:hiddenでクリップした状態のouter要素自身の
  // サイズはクリップにより高さが固定され変化を検知できないため、クリップされないinner要素側を監視する。
  const contentBodyRef = useRef<HTMLDivElement>(null);
  const [contentCollapsed, setContentCollapsed] = useState(true);
  const [contentOverflowing, setContentOverflowing] = useState(false);
  const cwHidden = !!note.contentWarning && contentCollapsed && !forceOpenCw;
  useEffect(() => {
    const el = contentBodyRef.current;
    if (!el) return;
    const observer = new ResizeObserver((entries) => {
      const rect = entries[0].contentRect;
      setContentOverflowing(rect.height > rect.width * 0.625);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [cwHidden]);
  // pending参照が「取り込む」で解決された場合のローカル反映（#234）。
  const [resolvedReplyId, setResolvedReplyId] = useState<string | null>(null);
  const [resolvedQuote, setResolvedQuote] = useState<Note | null>(null);
  const effectiveReplyId = resolvedReplyId ?? note.replyId;

  async function handleQuoteResolved(resolvedId: string) {
    try {
      setResolvedQuote(await api.notes.get(resolvedId));
    } catch {
      // 取得に失敗しても致命的ではない（引用元IDは解決済みのため次回リロードでは表示される）
    }
  }
  const sharedPollState = usePollState(note.id, note.poll);
  const linkCards = useLinkCards(note.id, note.linkCards);
  const poll = sharedPollState?.poll;
  const pollVoted = (sharedPollState?.votedByMe.length ?? 0) > 0;
  const [pollResults, setPollResults] = useState(false);
  const [pollSelection, setPollSelection] = useState<number[]>([]);
  const [pollPending, setPollPending] = useState(false);
  // 管理者権限で公開範囲外の投稿を見ているときは投票させない（本来見えない投稿のため）。
  const pollLocked = pollPending || !!note.visibleByAdminOverride;
  const [pollRenderedAt] = useState(() => Date.now());
  // フォロー状態は共有ストア（stores/followStatusStore）を参照する。プロフィール画面や
  // 同一ユーザーの他ポストのフォロースイッチと状態が一本化されるため、一方で操作するか
  // WebSocket の `followAccepted`（StreamingContext）を受けるだけで全ての表示に伝播する。
  // ストアに未登録（undefined）なら「まだ取得していない」ことを意味する。
  const {
    followStatus,
    activated: followSwitchActivated,
    popoverStyle: followSwitchStyle,
    loadingStatus,
    followActionPending,
    handleMouseEnter,
    handleToggleFollow,
  } = useFollowHoverSwitch(authorTarget, isAuthorSelf);

  // タイムラインAPIレスポンス（home/local/social/global）は note.user に閲覧者との
  // 関係（フォロー状態・ミュート・ブロック・リポストミュート）を事前付与済みのため、
  // ストア未登録ならそれを初期値としてシードする（既存の値があれば上書きしない、
  // stores/userRelationshipStore.ts の seedRelationshipIfAbsent 参照）。
  useEffect(() => {
    if (isAuthorSelf || note.user.followStatus === undefined) return;
    seedRelationshipIfAbsent(targetKey, {
      followStatus: note.user.followStatus,
      isMuted: note.user.isMuted ?? false,
      isBlocking: note.user.isBlocking ?? false,
      isBlockedBy: note.user.isBlockedBy ?? false,
      isRepostMuted: note.user.isRepostMuted ?? false,
    });
  }, [
    targetKey,
    isAuthorSelf,
    note.user.followStatus,
    note.user.isMuted,
    note.user.isBlocking,
    note.user.isBlockedBy,
    note.user.isRepostMuted,
  ]);

  const pollClosed =
    !!poll &&
    [poll.closed, poll.endTime]
      .filter(Boolean)
      .some((value) => new Date(value!).getTime() <= pollRenderedAt);

  async function submitPollVote(indexes: number[]) {
    if (!currentUser) {
      showError(t("home:noteCard.pollLoginRequired"));
      return;
    }
    setPollPending(true);
    try {
      const result = await api.notes.votePoll(note.id, indexes);
      setPollState(note.id, { poll: result.poll, votedByMe: indexes });
      setPollResults(true);
    } catch (error) {
      showError(getErrorMessage(error));
    } finally {
      setPollPending(false);
    }
  }

  // ブリッジポスト対応: ブリッジポスト自体（brid.gyが別プロトコルへ自動生成したコピー）に
  // 返信・リアクションしようとした場合、先に確認ダイアログを挟む
  // （「このまま返信/リアクション」or「元ポストを表示」、`docs/protocols.md`参照）。
  const [bridgeConfirm, setBridgeConfirm] = useState<
    { kind: "reply" } | { kind: "react"; emoji: string } | null
  >(null);

  function handleReply(e?: React.MouseEvent) {
    e?.stopPropagation();
    if (isGateReplyBlocked) {
      showError(t("home:noteCard.replyGateError"));
      return;
    }
    if (note.bridgeOriginalPostId) {
      setBridgeConfirm({ kind: "reply" });
      return;
    }
    openReply(note);
  }

  function handleToggleReaction(emoji: string) {
    if (note.bridgeOriginalPostId) {
      setBridgeConfirm({ kind: "react", emoji });
      return;
    }
    toggleReaction(emoji);
  }

  function confirmBridgeAction() {
    if (bridgeConfirm?.kind === "reply") {
      openReply(note);
    } else if (bridgeConfirm?.kind === "react") {
      toggleReaction(bridgeConfirm.emoji);
    }
    setBridgeConfirm(null);
  }

  function viewBridgeOriginal() {
    if (note.bridgeOriginalPostId) {
      navigate(`/notes/${note.bridgeOriginalPostId}`);
    }
    setBridgeConfirm(null);
  }

  function handleQuote(e?: React.MouseEvent) {
    e?.stopPropagation();
    if (isPrivateQuoteTarget) {
      showError(t("home:noteCard.privateQuoteError"));
      return;
    }
    if (isGateQuoteBlocked) {
      showError(t("home:noteCard.quoteGateError"));
      return;
    }
    openQuote(note);
  }

  const remoteInfo = remoteServerBadgeInfo({
    actorType: note.user.actorType,
    domain: note.user.domain,
    instance: note.user.instance,
  });

  return (
    <>
      <div className={styles.header}>
        <div
          className={`${styles.userContainer} ${hoverPopoverStyles.host}`}
          onMouseEnter={handleMouseEnter}
        >
          {followSwitchActivated && !isAuthorSelf && (
            <UserHoverPopover
              followStatus={followStatus}
              loadingStatus={loadingStatus}
              followActionPending={followActionPending}
              onToggle={handleToggleFollow}
              style={followSwitchStyle}
            />
          )}

          <UserContextMenu target={authorTarget}>
            <Link
              to={profilePath(note.user.username, note.user.domain)}
              className={styles.avatarLink}
              onClick={(e) => e.stopPropagation()}
            >
              <Avatar
                url={note.user.avatarUrl}
                name={note.user.displayName || note.user.username}
                size={large ? 48 : small ? 32 : 40}
              />
            </Link>
          </UserContextMenu>
          <span className={styles.names}>
            <span className={styles.nameRow}>
              <UserContextMenu target={authorTarget}>
                <Link
                  to={profilePath(note.user.username, note.user.domain)}
                  className={styles.displayNameLink}
                  onClick={(e) => e.stopPropagation()}
                >
                  <span className={styles.displayName}>
                    <DisplayName name={note.user.displayName} fallback={note.user.username} emojis={note.emojis} />
                  </span>
                </Link>
              </UserContextMenu>
              {linkToDetail ? (
                <Link
                  to={`/notes/${note.id}`}
                  className={styles.time}
                  onClick={(e) => e.stopPropagation()}
                >
                  <time>{formatDate(note.createdAt)}</time>
                </Link>
              ) : (
                <time className={styles.time}>{formatDate(note.createdAt)}</time>
              )}
            </span>
            <span className={styles.acctRow}>
              <UserContextMenu target={authorTarget}>
                <Link
                  to={profilePath(note.user.username, note.user.domain)}
                  className={styles.acctLink}
                  onClick={(e) => e.stopPropagation()}
                >
                  <span className={styles.acct}>
                    {acct(note)}
                    {badge && note.user.actorType === "remote_seiran" && (
                      <span className={styles.protoBadge} title={badge.label}>
                        {badge.iconUrl ? (
                          <img
                            src={badge.iconUrl}
                            alt={badge.icon}
                            className={styles.protoSeiranIcon}
                          />
                        ) : (
                          <TwemojiEmoji emoji={badge.icon} />
                        )}
                      </span>
                    )}
                    {delBadges.map((b) => (
                      <span
                        key={b.protocol}
                        className={styles.protoBadge}
                        title={b.label}
                      >
                        {b.protocol === "bsky" ? (
                          <img src={blueskyLogo} alt="" className={styles.deliveryBskyIcon} />
                        ) : (
                          <img src={fediverseLogo} alt="" className={styles.deliveryFediIcon} />
                        )}
                      </span>
                    ))}
                    {visBadge && (
                      <span className={styles.protoBadge} title={visBadge.label}>
                        <TwemojiEmoji emoji={visBadge.icon} />
                      </span>
                    )}
                  </span>
                </Link>
              </UserContextMenu>
              {remoteInfo && (
                <span
                  className={styles.remoteServerBadge}
                  style={{ "--server-color": remoteInfo.bg } as CSSProperties}
                  title={remoteInfo.label}
                >
                  {remoteInfo.useBlueskyLogo ? (
                    <img src={blueskyLogo} alt="" className={styles.remoteServerIcon} />
                  ) : (
                    remoteInfo.iconUrl && (
                      <RemoteImg src={remoteInfo.iconUrl} alt="" className={styles.remoteServerIcon} />
                    )
                  )}
                  <span className={styles.remoteServerLabel}>{remoteInfo.label}</span>
                </span>
              )}
            </span>
          </span>
        </div>
      </div>

      {(effectiveReplyId || note.replyStatus || note.quoteId) && (
        <div className={styles.relations}>
          {effectiveReplyId ? (
            <ReplyIndicator replyId={effectiveReplyId} onClimb={onReplyIndicatorClick} />
          ) : (
            note.replyStatus && (
              <PendingReferenceIndicator
                noteId={note.id}
                kind="reply"
                status={note.replyStatus}
                onResolved={setResolvedReplyId}
              />
            )
          )}
          {note.quoteId && (
            <Link
              to={`/notes/${note.quoteId}`}
              className={styles.relLink}
              onClick={(e) => e.stopPropagation()}
            >
              {t("home:noteCard.quoteSourceLink")}
            </Link>
          )}
        </div>
      )}

      {redactSuspendedAuthor ? (
        <p className={styles.body}>{t("home:noteCard.suspendedAuthorReference")}</p>
      ) : (
        <>
          {note.contentWarning && (
            <div className={styles.contentWarningWrap}>
              <div className={styles.contentWarningText}>
                <TwemojiEmoji emoji="⚠️" /> <ContentWarningText note={note} />
              </div>
            </div>
          )}
          {cwHidden && (
            <button
              type="button"
              className={`${styles.showAllButton} ${styles.showAllButtonStatic}`}
              onClick={(e) => {
                e.stopPropagation();
                setContentCollapsed(false);
              }}
            >
              {t("home:noteCard.showAllContent")}
            </button>
          )}
          {!cwHidden && (
            <div
              className={`${styles.contentBodyOuter} ${
                contentCollapsed && contentOverflowing ? styles.contentBodyCollapsed : ""
              }`}
            >
              <div ref={contentBodyRef}>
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
                <NoteAttachments attachments={note.attachments} />
                {linkCards.map((card) => (
                  <LinkCard key={card.url} card={card} />
                ))}
                {poll && (
                  <div className={styles.poll}>
                    {pollResults || pollVoted || pollClosed
                      ? poll.options.map((option, index) => (
                          <div
                            className={`${styles.pollOption} ${sharedPollState?.votedByMe.includes(index) ? styles.pollOptionVoted : ""}`}
                            key={option.name}
                          >
                            <span>
                              {sharedPollState?.votedByMe.includes(index) && "✓ "}
                              <EmojiText text={option.name} emojis={note.emojis} />
                            </span>
                            <span>
                              {t("home:noteCard.votes", { count: option.votes })}
                            </span>
                          </div>
                        ))
                      : poll.options.map((option, index) =>
                          poll.multiple ? (
                            <label className={styles.pollChoice} key={option.name}>
                              <input
                                type="checkbox"
                                checked={pollSelection.includes(index)}
                                disabled={pollLocked}
                                onChange={(e) =>
                                  setPollSelection((selected) =>
                                    e.target.checked
                                      ? [...selected, index]
                                      : selected.filter((i) => i !== index),
                                  )
                                }
                              />
                              <span>
                                <EmojiText text={option.name} emojis={note.emojis} />
                              </span>
                            </label>
                          ) : (
                            <button
                              className={styles.pollChoice}
                              key={option.name}
                              disabled={pollLocked}
                              onClick={(e) => {
                                e.stopPropagation();
                                void submitPollVote([index]);
                              }}
                            >
                              <EmojiText text={option.name} emojis={note.emojis} />
                            </button>
                          ),
                        )}
                    {pollClosed && (
                      <div className={styles.pollControls}>
                        <span className={styles.pollClosedLabel}>
                          {t("home:noteCard.pollClosed")}
                        </span>
                      </div>
                    )}
                    {!pollVoted && !pollClosed && (
                      <div className={styles.pollControls}>
                        {poll.multiple && !pollResults && (
                          <button
                            disabled={pollLocked || pollSelection.length === 0}
                            onClick={(e) => {
                              e.stopPropagation();
                              void submitPollVote(pollSelection);
                            }}
                          >
                            {t("home:noteCard.pollVoteButton")}
                          </button>
                        )}
                        <button
                          onClick={(e) => {
                            e.stopPropagation();
                            setPollResults((shown) => !shown);
                          }}
                        >
                          {pollResults
                            ? t("home:noteCard.pollBackToOptions")
                            : t("home:noteCard.pollShowResults")}
                        </button>
                        {poll.endTime && (
                          <PollCountdown endTime={poll.endTime} className={styles.pollRemaining} />
                        )}
                      </div>
                    )}
                  </div>
                )}
                {(note.quote || resolvedQuote) && (
                  <HiddenPostGate
                    post={resolvedQuote ?? note.quote!}
                    wrapClassName={styles.pendingQuoteWrap}
                  >
                    <QuoteCard note={resolvedQuote ?? note.quote!} />
                  </HiddenPostGate>
                )}
                {!note.quote && !resolvedQuote && note.quoteStatus && (
                  <div className={styles.pendingQuoteWrap}>
                    <PendingReferenceIndicator
                      noteId={note.id}
                      kind="quote"
                      status={note.quoteStatus}
                      onResolved={handleQuoteResolved}
                    />
                  </div>
                )}
              </div>
              {contentCollapsed && contentOverflowing && (
                <button
                  type="button"
                  className={styles.showAllButton}
                  onClick={(e) => {
                    e.stopPropagation();
                    setContentCollapsed(false);
                  }}
                >
                  {t("home:noteCard.showAllContent")}
                </button>
              )}
            </div>
          )}
        </>
      )}

      {note.parentOriginalId && (
        <Link
          to={`/notes/${note.parentOriginalId}`}
          className={styles.originalLink}
          onClick={(e) => e.stopPropagation()}
          title={t("home:noteCard.originalLinkTitle")}
        >
          {t("home:noteCard.originalLinkText")}
        </Link>
      )}

      <NoteCardActions
        noteId={note.id}
        subjectActorId={String(note.user.id)}
        subjectLabel={t("home:noteCard.reportSubject", {
          username: note.user.username,
        })}
        replyCount={note.replyCount}
        quoteCount={note.quoteCount}
        repostCount={note.repostCount}
        reactions={displayReactions}
        viaRepostId={viaRepost?.id}
        reactionPending={reactionPending}
        onToggleReaction={handleToggleReaction}
        onReply={handleReply}
        onQuote={handleQuote}
        isPrivateQuoteTarget={isPrivateQuoteTarget}
        isGateReplyBlocked={isGateReplyBlocked}
        isGateQuoteBlocked={isGateQuoteBlocked}
        reposted={reposted}
        reposting={reposting}
        unreposting={unreposting}
        repostCoolingDown={repostCoolingDown}
        isPrivateRepostTarget={isPrivateRepostTarget}
        onRepost={handleRepost}
        isSelf={isSelf}
        pinned={pinned}
        pinning={pinning}
        onTogglePin={handleTogglePin}
        deleting={deleting}
        onDelete={handleDelete}
        redraft={
          // リポスト（本文を持たないラッパ）とDMは編集して投稿し直す対象ではない。
          isSelf && !note.renote && note.visibility !== "direct"
            ? {
                blockReason: redraftBlock,
                onMenuOpen: checkRedraftTargets,
                pollVoters: note.poll?.votersCount ?? 0,
                overwritesDraft: redraftOverwritesDraft,
                onRedraft: handleRedraft,
              }
            : undefined
        }
        edit={
          isSelf
            ? {
                canEdit: (now) => canEditNote(note, now),
                federateToBsky: note.deliverBsky && !note.contentWarning,
              }
            : undefined
        }
        indent={!large}
        locked={note.visibleByAdminOverride}
      />

      <Modal
        open={bridgeConfirm !== null}
        onClose={() => setBridgeConfirm(null)}
        title={t("home:noteCard.bridgeConfirmModal.title")}
      >
        <p className={styles.modalText}>{t("home:noteCard.bridgeConfirmModal.body")}</p>
        <div className={styles.modalActions}>
          <button className={styles.modalSecondary} onClick={confirmBridgeAction}>
            {bridgeConfirm?.kind === "react"
              ? t("home:noteCard.bridgeConfirmModal.confirmReactButton")
              : t("home:noteCard.bridgeConfirmModal.confirmReplyButton")}
          </button>
          <button className={styles.modalPrimaryDanger} onClick={viewBridgeOriginal}>
            {t("home:noteCard.bridgeConfirmModal.viewOriginalButton")}
          </button>
        </div>
      </Modal>
    </>
  );
}

/**
 * リポストラッパーの先頭行（🔁 + リポストした人 + リポスト日時へのリンク）。
 * 元投稿の取り込み状況（正常/非公開/pending/gone）によらず、
 * リポストラッパー自身（note.id）の詳細ページへは常に遷移できる必要があるため、
 * renote/renoteId/renoteStatusの各分岐で共通利用する。
 */
function RepostRail({ note }: { note: Note }) {
  const { t } = useTranslation();
  const { user: currentUser } = useAuth();
  const suffix = t("home:noteCard.repostedSuffix");
  const targetKey = profileQuery(note.user.username, note.user.domain);
  const isSelf =
    !!currentUser &&
    currentUser.username === note.user.username &&
    (!note.user.domain || note.user.domain === window.location.hostname);

  // note.user はリポストした人（PostContent側の著者とは別人）。タイムラインAPI
  // レスポンスに事前付与された関係情報をストア未登録時のみシードする（NoteCard本体の
  // シード処理と同じ理由、stores/userRelationshipStore.ts の seedRelationshipIfAbsent 参照）。
  useEffect(() => {
    if (isSelf || note.user.followStatus === undefined) return;
    seedRelationshipIfAbsent(targetKey, {
      followStatus: note.user.followStatus,
      isMuted: note.user.isMuted ?? false,
      isBlocking: note.user.isBlocking ?? false,
      isBlockedBy: note.user.isBlockedBy ?? false,
      isRepostMuted: note.user.isRepostMuted ?? false,
    });
  }, [
    targetKey,
    isSelf,
    note.user.followStatus,
    note.user.isMuted,
    note.user.isBlocking,
    note.user.isBlockedBy,
    note.user.isRepostMuted,
  ]);

  const repostTarget: UserRelationshipTarget = {
    username: note.user.username,
    domain: note.user.domain,
    actorId: String(note.user.id),
    reportLabel: `@${note.user.username}${note.user.domain ? `@${note.user.domain}` : ""}`,
  };

  return (
    <div className={styles.rail}>
      <TwemojiEmoji emoji="🔁" />{" "}
      <UserLinkTag
        target={repostTarget}
        to={profilePath(note.user.username, note.user.domain)}
        className={styles.repostUser}
        title={acct(note)}
      >
        <strong>
          <DisplayName name={note.user.displayName} fallback={note.user.username} emojis={note.emojis} />
        </strong>
      </UserLinkTag>{" "}
      {t("home:noteCard.repostedConnector")}{" "}
      <Link
        to={`/notes/${note.id}`}
        className={styles.repostTime}
        onClick={(e) => e.stopPropagation()}
      >
        {formatDate(note.createdAt)}
      </Link>
      {suffix && <> {suffix}</>}
    </div>
  );
}

export default function NoteCard({
  note,
  linkToDetail = true,
  large = false,
  small = false,
  forceOpenCw = false,
  onReplyIndicatorClick,
  isMainSubject = false,
  stacked = false,
}: NoteCardProps) {
  const { t } = useTranslation();
  const [hidden, setHidden] = useState(false);
  // pendingなリポスト対象が「取り込む」で解決された場合のローカル反映（#234）。
  const [resolvedRenote, setResolvedRenote] = useState<Note | null>(null);
  const sizeClass = [large ? styles.large : small ? styles.small : "", stacked ? styles.stacked : ""].join(" ");

  if (hidden) return null;

  async function handleRenoteResolved(resolvedId: string) {
    try {
      setResolvedRenote(await api.notes.get(resolvedId));
    } catch {
      // 取得に失敗しても致命的ではない（対象IDは解決済みのため次回リロードでは表示される）
    }
  }

  const effectiveRenote = note.renote ?? resolvedRenote;
  if (effectiveRenote) {
    return (
      <article className={`${styles.card} ${sizeClass}`}>
        <RepostRail note={note} />
        {/* ミュート・ブロック相手の投稿のリポストはタイムラインには来ないが、リポストした人のプロフィールには出る。 */}
        <HiddenPostGate post={effectiveRenote} wrapClassName={styles.pendingQuoteWrap}>
          <PostContent
            note={effectiveRenote}
            // 元投稿は常にリポストラッパー自身(note)とは別ページのため、
            // 親から渡されたlinkToDetail（詳細ページ自身が自分自身へのリンクを消すためのフラグ）
            // を伝播させず、常にリンクを有効にする。
            linkToDetail
            large={large}
            small={small}
            onUnreposted={() => setHidden(true)}
            onDeleted={() => setHidden(true)}
            forceOpenCw={forceOpenCw}
            onReplyIndicatorClick={onReplyIndicatorClick}
            viaRepost={note}
          />
        </HiddenPostGate>
      </article>
    );
  }

  // renoteId はあるが renote が欠落している場合、元ポストが非公開（プライベート/ひかえめ）で
  // 閲覧者から見えないケース（embed_renotes の可視性ガードによるもの）。
  if (note.renoteId) {
    return (
      <article className={`${styles.card} ${sizeClass}`}>
        <RepostRail note={note} />
        <p className={styles.unavailableNote}>
          {t("home:noteCard.unavailableRepost")}
        </p>
      </article>
    );
  }

  // 対象が見当たらないが誰かが何かをリポストしたこと自体は分かるケース
  // （取り込み時にリポスト対象のフェッチに失敗した、#230〜#232）。
  if (note.renoteStatus) {
    return (
      <article className={`${styles.card} ${sizeClass}`}>
        <RepostRail note={note} />
        <div className={styles.pendingQuoteWrap}>
          <PendingReferenceIndicator
            noteId={note.id}
            kind="repost"
            status={note.renoteStatus}
            onResolved={handleRenoteResolved}
          />
        </div>
      </article>
    );
  }

  return (
    <article
      className={`${styles.card} ${sizeClass} ${
        note.visibleByAdminOverride ? styles.adminOverride : ""
      }`}
    >
      {stacked && (
        <div className={`${styles.rail} ${styles.railSpacer}`} aria-hidden>
          <TwemojiEmoji emoji="🔁" />
        </div>
      )}
      <PostContent
        note={note}
        linkToDetail={linkToDetail}
        large={large}
        small={small}
        onDeleted={() => setHidden(true)}
        forceOpenCw={forceOpenCw}
        onReplyIndicatorClick={onReplyIndicatorClick}
        isMainSubject={isMainSubject}
      />
    </article>
  );
}
