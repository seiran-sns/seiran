import { CSSProperties, useCallback, useEffect, useRef, useState } from "react";
import {
  Link,
  useParams,
  useSearchParams,
} from "react-router-dom";
import { useTranslation } from "react-i18next";
import { api, ProfileFeedItem, UserProfile, getErrorMessage } from "../api/client";
import ActionsMenu from "../components/common/ActionsMenu";
import Modal from "../components/common/Modal";
import RemoteBanner from "../components/common/RemoteBanner";
import ReportModal from "../components/report/ReportModal";
import Tabs from "../components/common/Tabs";
import AppShell from "../components/layout/AppShell";
import EmojiText from "../components/note/EmojiText";
import NoteCard from "../components/note/NoteCard";
import RichHtml from "../components/note/RichHtml";
import ProfileBio from "../components/note/ProfileBio";
import { toProfileHtml } from "../lib/profileHtml";
import { useResolvedLinks } from "../hooks/useResolvedLinks";
import ProfileFeedFilterBar, {
  EMPTY_PROFILE_FEED_FILTER,
  ProfileFeedFilterState,
  toProfileFeedQuery,
} from "../components/note/ProfileFeedFilterBar";
import ProfileFeedList from "../components/note/ProfileFeedList";
import FollowListPanel from "../components/right/FollowListPanel";
import { useAuth } from "../contexts/AuthContext";
import { useLogoutCount } from "../hooks/useLogoutCount";
import { useToast } from "../contexts/ToastContext";
import { useCursorPagination } from "../hooks/useCursorPagination";
import { useIsNarrowViewport } from "../hooks/useIsNarrowViewport";
import { useUserRelationshipMenu } from "../hooks/useUserRelationshipMenu";
import ModerationDialogs from "../components/note/ModerationDialogs";
import { profilePath, profileQuery, remoteProfileUrl, remoteServerBadgeInfo } from "../lib/format";
import { getRemoteFollowSummary } from "../lib/remoteFollowSummaryCache";
import { setRelationship } from "../stores/userRelationshipStore";
import RemoteImg from "../components/common/RemoteImg";
import panel from "../components/common/Panel.module.css";
import TwemojiText from "../components/common/TwemojiText";
import blueskyLogo from "../assets/bluesky-logo.svg";
import fediverseLogo from "../assets/fediverse-logo.svg";
import styles from "./ProfilePage.module.css";
import DisplayName from "../components/common/DisplayName";

const PAGE_SIZE = 20;

export default function ProfilePage() {
  const { t } = useTranslation();
  const { showError } = useToast();
  const [searchParams] = useSearchParams();
  const { acct } = useParams<{ acct: string }>();
  // permalink `/@handle`（#36）を優先し、旧 `/profile?q=` も後方互換で受ける。
  const q = acct ? acct.replace(/^@/, "") : (searchParams.get("q") ?? "");

  const [profile, setProfile] = useState<UserProfile | null>(null);
  const [resolvedLinks, setResolvedLinks] = useResolvedLinks(undefined);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [bridgeModalOpen, setBridgeModalOpen] = useState(false);
  // 狭幅では右ペインが無いため、ピン留め・最新ポストの両方を中央ペインへ連続表示する（#61）。
  const isNarrow = useIsNarrowViewport();
  // 右ペイン（狭幅では中央ペイン）のタブ状態: 0=投稿, 1=フォロー中, 2=フォロワー（#56）。
  // プロフィール切替時にリセットする（他ユーザーのフォロワータブを見たまま遷移してもタブは投稿に戻る）。
  const [rightTab, setRightTab] = useState(0);
  // 狭幅専用タブシート（ピン留め統合、下記narrowTabbedSection）のタブ状態。ピン留めがあれば
  // 0=ピン留め・無ければ0=投稿から始まる。rightTabと同じくプロフィール切替時にリセットする。
  const [narrowTab, setNarrowTab] = useState(0);
  // 狭幅タブシートにピン留めタブが挿入されるかどうか。挿入される場合、投稿/フォロー中/
  // フォロワーのインデックスは1つずつ後ろにずれる（下記narrowTabItems・followCountBtn参照）。
  const hasPinned = !!profile && profile.pinned_posts.length > 0;
  // プロフィールカードのフォロー中/フォロワー人数表示（#68）。fediアクターの場合、
  // ローカルDB把握分（`profile.following_count`等）ではなくリモート直接取得とブレンドした
  // 実数（`total_count`）で上書きする。取得できるまでは undefined のままローカル値を表示する。
  const [blendedCounts, setBlendedCounts] = useState<{
    following?: number;
    followers?: number;
  }>({});

  // 投稿＋リアクションイベント混合フィードの無限スクロール（#64、絵文字リアクションイベント
  // 混合表示）。初回・追加取得とも `GET /api/users/posts`（`includeReactions=true`）から
  // `until_id` カーソルで取得する。
  const actorIdRef = useRef<string | undefined>(undefined);
  const [postsLoading, setPostsLoading] = useState(false);
  // アクティビティタブの絞り込み条件（種別・メディア添付）。プロフィールを切り替えたら捨てる。
  const [feedFilter, setFeedFilter] = useState<ProfileFeedFilterState>(EMPTY_PROFILE_FEED_FILTER);
  const feedQuery = toProfileFeedQuery(feedFilter);
  const feedFilterKey = JSON.stringify(feedQuery);
  const feedQueryRef = useRef(feedQuery);
  feedQueryRef.current = feedQuery;
  // 最後に取得した絞り込み条件。プロフィール切替で条件を捨てた分は再取得しない（下記effect参照）。
  const loadedFeedKeyRef = useRef(feedFilterKey);

  const onError = useCallback(
    (e: unknown) => showError(getErrorMessage(e)),
    [showError],
  );
  const fetchPage = useCallback((untilId: string) => {
    // actorIdRef は profile 取得完了後にのみ設定され、hasMore も同時に true になるため、
    // loadMore が呼ばれる時点では必ず値が入っている。
    return api.users.posts(actorIdRef.current as string, {
      limit: PAGE_SIZE,
      until_id: untilId,
      exclude_direct: true,
      ...feedQueryRef.current,
    });
  }, []);
  // 初回ページ取得（`actor_id` が無い＝DB未登録のリモートアクターは常に空）。
  const fetchInitialFeed = useCallback((actorId?: string): Promise<ProfileFeedItem[]> => {
    if (!actorId) return Promise.resolve([]);
    return api.users.posts(actorId, { limit: PAGE_SIZE, exclude_direct: true, ...feedQueryRef.current });
  }, []);
  const {
    items: posts,
    setItems: setPosts,
    hasMore,
    setHasMore,
    loadingMore,
    loadMore: loadMorePosts,
  } = useCursorPagination<ProfileFeedItem>(
    fetchPage,
    (item) => (item.kind === "note" ? item.note.id : item.event.id),
    PAGE_SIZE,
    onError,
    undefined,
    feedFilterKey,
  );

  const { user } = useAuth();
  const logoutCount = useLogoutCount();

  useEffect(() => {
    if (!q) return;
    let cancelled = false;
    setLoading(true);
    setError("");
    setProfile(null);
    setPosts([]);
    setRightTab(0);
    setNarrowTab(0);
    setFeedFilter(EMPTY_PROFILE_FEED_FILTER);
    feedQueryRef.current = {};
    loadedFeedKeyRef.current = JSON.stringify({});
    actorIdRef.current = undefined;
    setBlendedCounts({});
    api.users
      .profile(q)
      .then((p) => {
        if (cancelled) return;
        setProfile(p);
        setResolvedLinks(p.link_resolutions ?? {});
        setRelationship(profileQuery(p.username, p.domain), {
          followStatus: p.follow_status,
          isMuted: p.is_muted,
          isBlocking: p.is_blocking,
          isBlockedBy: p.is_blocked_by,
          isRepostMuted: p.is_repost_muted,
        });
        actorIdRef.current = p.actor_id;
        setPostsLoading(true);
        fetchInitialFeed(p.actor_id)
          .then((items) => {
            if (cancelled) return;
            setPosts(items);
            setHasMore(!!p.actor_id && items.length >= PAGE_SIZE);
          })
          .catch((e) => !cancelled && onError(e))
          .finally(() => !cancelled && setPostsLoading(false));
        // フォロー中/フォロワータブがまだ開かれていない段階から先読みを開始する（#68）。
        // 結果はプロフィールカードの人数表示のブレンドにも使う。
        if (p.actor_id && p.actor_type === "fedi") {
          const actorId = p.actor_id;
          getRemoteFollowSummary(actorId, "following")
            .then(
              (res) =>
                !cancelled &&
                setBlendedCounts((c) => ({ ...c, following: res.total_count })),
            )
            .catch(() => {});
          getRemoteFollowSummary(actorId, "followers")
            .then(
              (res) =>
                !cancelled &&
                setBlendedCounts((c) => ({ ...c, followers: res.total_count })),
            )
            .catch(() => {});
        }
      })
      .catch((e) => !cancelled && setError(getErrorMessage(e)))
      .finally(() => !cancelled && setLoading(false));
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [q, logoutCount]);

  // 絞り込み条件が変わったら、その条件で先頭ページから取得し直す（プロフィール取得前は何もしない）。
  useEffect(() => {
    if (loadedFeedKeyRef.current === feedFilterKey) return;
    loadedFeedKeyRef.current = feedFilterKey;
    const actorId = actorIdRef.current;
    if (!actorId) return;
    let cancelled = false;
    setPostsLoading(true);
    fetchInitialFeed(actorId)
      .then((items) => {
        if (cancelled) return;
        setPosts(items);
        setHasMore(items.length >= PAGE_SIZE);
      })
      .catch((e) => !cancelled && onError(e))
      .finally(() => !cancelled && setPostsLoading(false));
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [feedFilterKey]);

  const isLocal = profile?.actor_type === "local";
  const isBridge = !!profile?.bridge_real_handle;
  const isSelf = isLocal && !!user && user.username === profile?.username;
  // サーバー名表示エリア（IDのすぐ下、#NoteCardリモートサーバー表示と共通のロジック）。
  const remoteInfo = profile
    ? remoteServerBadgeInfo({
        actorType: profile.actor_type,
        domain: profile.domain,
        instance: profile.instance,
      })
    : null;

  function followTarget(): string {
    if (!profile) return "";
    // ローカルユーザーはユーザー名のみ、AP は ap_uri、Bsky は at_did（DID）
    if (profile.actor_type === "local") return profile.username;
    return (
      profile.ap_uri ||
      profile.at_did ||
      `${profile.username}@${profile.domain}`
    );
  }

  // ブロック・ミュートは相手のプロフィールに表示中の投稿一覧（recent_posts）自体の
  // 表示可否も変える（actor_is_hidden_for_viewer によるタイムラインフィルタ）ため、
  // 操作成功時（menuのonChanged）にプロフィール全体を取り直して反映する。
  async function refreshProfile() {
    if (!q) return;
    try {
      const p = await api.users.profile(q);
      setProfile(p);
      setResolvedLinks(p.link_resolutions ?? {});
      // ブロックはフォロー関係の強制解除を伴う副作用があるため、menuのpatch（操作対象の
      // フィールドのみの更新）では追従できない。サーバーの最新値で関係全体を上書きする。
      setRelationship(profileQuery(p.username, p.domain), {
        followStatus: p.follow_status,
        isMuted: p.is_muted,
        isBlocking: p.is_blocking,
        isBlockedBy: p.is_blocked_by,
        isRepostMuted: p.is_repost_muted,
      });
      const items = await fetchInitialFeed(p.actor_id);
      setPosts(items);
      setHasMore(!!p.actor_id && items.length >= PAGE_SIZE);
    } catch {
      // ベストエフォート（ブロック/ミュート操作自体は既に成功しているため、再取得失敗はエラー表示しない）
    }
  }

  const menu = useUserRelationshipMenu(
    {
      username: profile?.username ?? "",
      domain: profile?.domain,
      target: followTarget(),
      actorId: profile?.actor_id,
      isBridge,
      reportLabel: profile
        ? `@${profile.username}${profile.domain ? `@${profile.domain}` : ""}`
        : "",
    },
    { onChanged: () => refreshProfile() },
  );
  const followStatus = menu.followStatus;

  // フォロー時のインターセプト（Doc5 §3.2）: ブリッジユーザーなら確認モーダルを割り込ませる。
  function handleFollowClick() {
    if (isBridge) {
      setBridgeModalOpen(true);
    } else {
      menu.doFollow();
    }
  }

  function closeBridgeModal() {
    setBridgeModalOpen(false);
  }

  const center = (
    <>
      {profile && remoteProfileUrl(profile) && (
        <RemoteBanner
          message={t("common:remoteBanner.user")}
          url={remoteProfileUrl(profile) as string}
          protocol={profile.actor_type === "bsky" ? "bsky" : "fedi"}
        />
      )}
      {/* 実ユーザーワープ（Doc5 §3.1）: ブリッジユーザーなら並べて表示する
          （ブリッジポストの「元ポストを表示」ヘッダと同じ形式）。 */}
      {profile && isBridge && (
        <RemoteBanner
          message={t("common:remoteBanner.bridgeUser")}
          url={`/${profile.bridge_real_handle}`}
          linkLabel={t("common:remoteBanner.viewRealUser")}
          protocol={profile.bridge_protocol === "bsky" ? "bsky" : "fedi"}
          internal
        />
      )}
      {profile?.is_suspended && (
        <p className={styles.suspendedBanner}>{t("profile:profilePage.suspendedBanner")}</p>
      )}

      {loading && <p className={panel.message}>{t("common:loading")}</p>}
      {error && <p className={panel.message}>{error}</p>}

      {profile && (
        <div className={styles.card}>
          {profile.banner_url && (
            <div className={styles.bannerWrap}>
              <img src={profile.banner_url} alt="" className={styles.bannerImg} />
              <div className={styles.avatarOnBanner}>
                {profile.avatar_url ? (
                  <img
                    src={profile.avatar_url}
                    alt=""
                    className={styles.avatarImg}
                  />
                ) : (
                  ((profile.display_name || profile.username)[0]?.toUpperCase() ??
                  "?")
                )}
              </div>
            </div>
          )}

          {!profile.banner_url && (
            <div className={styles.avatarLarge}>
              {profile.avatar_url ? (
                <img
                  src={profile.avatar_url}
                  alt=""
                  className={styles.avatarImg}
                />
              ) : (
                ((profile.display_name || profile.username)[0]?.toUpperCase() ??
                "?")
              )}
            </div>
          )}

          <div className={styles.names}>
            <span className={styles.displayName}>
              <DisplayName name={profile.display_name} fallback={profile.username} emojis={profile.emojis} />
            </span>
            {isLocal ? (
              <>
                {/* ローカルユーザーは他サーバーが存在しないためサーバー名表示エリアを持たず、
                    代わりにFedi形式・Bsky形式の両IDを2行で書き並べる。 */}
                <span className={styles.acct}>
                  <img src={fediverseLogo} alt="" className={styles.acctProtoIcon} />
                  @{profile.username}@{profile.domain}
                  {profile.is_suspended && (
                    <span className={styles.suspendedBadge}>
                      {t("profile:profilePage.suspendedBadge")}
                    </span>
                  )}
                </span>
                {/* DID を作らない（シングルホストモード）なら Bluesky 側の ID は存在しないので出さない。
                    DNS TXT 登録完了待ちの間は、まだ Bluesky から見えないことを薄い表示とバッジで示す。 */}
                {profile.did_status !== "none" && (
                  <span
                    className={`${styles.acct} ${profile.did_status === "pending_dns" ? styles.acctPreparing : ""}`}
                  >
                    <img src={blueskyLogo} alt="" className={styles.acctProtoIcon} />
                    @{profile.username}.{profile.domain}
                    {profile.did_status === "pending_dns" && (
                      <span
                        className={styles.preparingBadge}
                        title={t("profile:profilePage.blueskyPreparingTitle")}
                      >
                        {t("profile:profilePage.blueskyPreparingBadge")}
                      </span>
                    )}
                  </span>
                )}
              </>
            ) : profile.actor_type === "remote_seiran" ? (
              <>
                {/* remote_seiran（他seiranサーバーとの結婚成立済みアクター）はローカル
                    ユーザーと同じくFedi・Bsky両方の実体を持つため、2行で書き並べる。 */}
                <span className={styles.acct}>
                  <img src={fediverseLogo} alt="" className={styles.acctProtoIcon} />
                  @{profile.username}@{profile.domain}
                </span>
                {profile.at_handle && (
                  <span className={styles.acct}>
                    <img src={blueskyLogo} alt="" className={styles.acctProtoIcon} />
                    @{profile.at_handle}
                  </span>
                )}
              </>
            ) : (
              <span className={styles.acct}>
                {profile.actor_type === "bsky" && (
                  <img src={blueskyLogo} alt="" className={styles.acctProtoIcon} />
                )}
                {profile.actor_type === "fedi" && (
                  <img src={fediverseLogo} alt="" className={styles.acctProtoIcon} />
                )}
                @{profile.username}
                {profile.domain &&
                  profile.domain !== window.location.hostname &&
                  `@${profile.domain}`}
              </span>
            )}
          </div>

          {/* サーバー名表示エリア（NoteCardの#NoteCardリモートサーバー表示と共通、
              #46の🌐Fediverse/🦋Blueskyバッジの代替）。ローカルユーザーには表示しない。 */}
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

          {profile.actor_id && (
            <div className={styles.followCounts}>
              <button
                type="button"
                className={styles.followCountBtn}
                onClick={() => {
                  setRightTab(1);
                  setNarrowTab(hasPinned ? 2 : 1);
                }}
              >
                <strong>
                  {blendedCounts.following ?? profile.following_count}
                </strong>{" "}
                {t("profile:profilePage.followingCountLabel")}
              </button>
              <button
                type="button"
                className={styles.followCountBtn}
                onClick={() => {
                  setRightTab(2);
                  setNarrowTab(hasPinned ? 3 : 2);
                }}
              >
                <strong>
                  {blendedCounts.followers ?? profile.follower_count}
                </strong>{" "}
                {t("profile:profilePage.followerCountLabel")}
              </button>
            </div>
          )}

          <div className={styles.badges}>
            {profile.is_paired && (
              <span
                className={`${styles.badge} ${styles.pairedBadge}`}
                title={t("profile:profilePage.pairedBadgeTitle")}
              >
                <TwemojiText text={`🀄 ${t("profile:profilePage.pairedBadge")}`} />
              </span>
            )}
          </div>

          <ProfileBio profile={profile} resolvedLinks={resolvedLinks} className={styles.bio} />

          {/* プロフィールのキーバリュー項目（#62） */}
          {profile.profile_fields.length > 0 && (
            <div className={styles.identity}>
              {profile.profile_fields.map((field, i) => (
                <div className={styles.idRow} key={i}>
                  <span className={styles.idLabel}>
                    <EmojiText text={field.name} emojis={profile.emojis} />
                  </span>
                  <span className={styles.idValue}>
                    <RichHtml
                      html={toProfileHtml(field.value, profile.actor_type)}
                      emojis={profile.emojis}
                      resolvedLinks={resolvedLinks}
                    />
                  </span>
                </div>
              ))}
            </div>
          )}

          {/* プロフィールの「別のアカウント」（alsoKnownAs、seiran独自拡張）。現状ローカル
              ユーザーのみ対応（public_listsと同様、リモートは将来課題）。 */}
          {profile.also_known_as.length > 0 && (
            <div className={styles.akaRow}>
              {profile.also_known_as.map((item) => (
                <Link
                  key={item.actor_id}
                  to={profilePath(item.username, item.domain)}
                  className={styles.akaBadge}
                >
                  <span className={styles.akaBadgeAvatar}>
                    {item.avatar_url ? (
                      <img src={item.avatar_url} alt="" />
                    ) : (
                      <span>{(item.display_name || item.username)[0]?.toUpperCase()}</span>
                    )}
                  </span>
                  <DisplayName name={item.display_name} fallback={item.username} emojis={item.emojis} />
                  {item.verified && (
                    <span
                      className={styles.akaBadgeVerified}
                      title={t("profile:profilePage.alsoKnownAsVerifiedTitle")}
                    >
                      ✅
                    </span>
                  )}
                </Link>
              ))}
            </div>
          )}

          {isSelf && (
            <div className={styles.followArea}>
              <Link className={styles.editBtn} to="/settings/profile">
                {t("profile:profilePage.editProfileButton")}
              </Link>
            </div>
          )}

          {!isSelf && !user && (
            <div className={styles.followArea}>
              <p className={styles.loginGuidance}>
                {t("profile:profilePage.loginGuidance")}
              </p>
            </div>
          )}

          {!isSelf && user && (
            <div className={styles.followArea}>
              {profile.is_followed && (
                <span className={styles.followedByBadge}>
                  {t("profile:profilePage.followedByLabel")}
                </span>
              )}
              {followStatus === "accepted" && (
                <>
                  <span className={styles.followingBadge}>
                    {t("profile:profilePage.followingBadge")}
                  </span>
                  <button
                    className={styles.unfollowBtn}
                    onClick={menu.doUnfollow}
                    disabled={menu.followActionPending}
                  >
                    {menu.followActionPending
                      ? t("profile:profilePage.unfollowingButton")
                      : t("profile:profilePage.unfollowButton")}
                  </button>
                </>
              )}
              {followStatus === "pending" && (
                <>
                  <span className={styles.pendingBadge}>
                    {t("profile:profilePage.pendingBadge")}
                  </span>
                  <button
                    className={styles.unfollowBtn}
                    onClick={menu.doUnfollow}
                    disabled={menu.followActionPending}
                  >
                    {menu.followActionPending
                      ? t("profile:profilePage.unfollowingButton")
                      : t("profile:profilePage.unfollowButton")}
                  </button>
                </>
              )}
              {followStatus === "not_following" && (
                <button
                  className={styles.followBtn}
                  onClick={handleFollowClick}
                  disabled={
                    menu.followActionPending ||
                    !!menu.relationship?.isBlockedBy ||
                    !!menu.relationship?.isBlocking
                  }
                >
                  {menu.followActionPending
                    ? t("profile:profilePage.followingSubmitButton")
                    : t("profile:profilePage.followButton")}
                </button>
              )}
              {menu.relationship?.isBlockedBy && (
                <span className={styles.pendingBadge}>
                  {t("profile:profilePage.blockedByNotice")}
                </span>
              )}
              <ActionsMenu
                triggerTitle={t("profile:profilePage.actionsMenuTitle")}
                onOpen={menu.loadMenuData}
                items={menu.items.map((item) =>
                  item.key === "follow"
                    ? {
                        ...item,
                        onClick: handleFollowClick,
                        disabled:
                          menu.followActionPending ||
                          !!menu.relationship?.isBlockedBy ||
                          !!menu.relationship?.isBlocking,
                      }
                    : item,
                )}
              />
            </div>
          )}
        </div>
      )}
    </>
  );

  // ピン留めポスト（#61）: プロフィールカード直下に表示。多すぎるピン留めが最新ポスト一覧の
  // 邪魔をしないよう、最新ポストとは別セクションにする。
  const pinnedSection = profile && profile.pinned_posts.length > 0 && (
    <>
      <div className={panel.rightHeader}>
        {t("profile:profilePage.pinnedHeader")}
      </div>
      {profile.pinned_posts.map((post) => (
        <NoteCard key={post.id} note={post} />
      ))}
    </>
  );

  // 公開リスト一覧（#63）。現状ローカルユーザーのみ表示（リモートは将来課題）。
  const listsSection = profile && profile.public_lists.length > 0 && (
    <>
      <div className={panel.rightHeader}>
        {t("profile:profilePage.publicListsHeader")}
      </div>
      <div className={styles.listsRow}>
        {profile.public_lists.map((l) => (
          <Link key={l.id} to={`/lists/${l.id}`} className={styles.listBadge}>
            {l.name}{" "}
            <span className={styles.listBadgeCount}>{l.member_count}</span>
          </Link>
        ))}
      </div>
    </>
  );

  const feedSection = (
    <>
      <ProfileFeedFilterBar filter={feedFilter} onChange={setFeedFilter} />
      <ProfileFeedList
        items={posts}
        loading={postsLoading}
        emptyMessage={t("profile:profilePage.noPosts")}
        onLoadMore={loadMorePosts}
        hasMore={hasMore}
        loadingMore={loadingMore}
      />
    </>
  );

  const recentSection = profile && (
    <>
      <div className={panel.rightHeader}>
        {t("profile:profilePage.postsHeader")}
      </div>
      {feedSection}
    </>
  );

  // 投稿/フォロー中/フォロワーのタブシート（#56）。actor_id を持たない（DB未登録の）
  // リモートアクターはフォロー一覧を取得できないため、従来通り投稿一覧のみ表示する。
  const followTabsSection = profile && profile.actor_id && (
    <>
      <Tabs
        tabs={[
          t("profile:profilePage.postsHeader"),
          t("profile:profilePage.followingTab"),
          t("profile:profilePage.followersTab"),
        ]}
        active={rightTab}
        onChange={setRightTab}
      />
      {rightTab === 0 && feedSection}
      {rightTab === 1 && (
        <FollowListPanel
          actorId={profile.actor_id}
          kind="following"
          onError={onError}
          isRemoteFedi={profile.actor_type === "fedi"}
        />
      )}
      {rightTab === 2 && (
        <FollowListPanel
          actorId={profile.actor_id}
          kind="followers"
          onError={onError}
          isRemoteFedi={profile.actor_type === "fedi"}
        />
      )}
    </>
  );

  const tabbedSection = followTabsSection ?? recentSection;

  // 狭幅専用: ピン留めを1番目（デフォルト）タブとして統合したタブシート。広幅では
  // ピン留め・タブシートを別セクションとして分けて表示するが（下記）、狭幅では中央ペインへ
  // 連続して並べると縦に長くなりすぎるため、ピン留めをタブの1項目に統合してsticky固定する。
  const narrowTabItems = profile
    ? [
        ...(hasPinned
          ? [
              {
                label: t("profile:profilePage.pinnedHeader"),
                content: (
                  <>
                    {profile.pinned_posts.map((post) => (
                      <NoteCard key={post.id} note={post} />
                    ))}
                  </>
                ),
              },
            ]
          : []),
        {
          label: t("profile:profilePage.postsHeader"),
          content: feedSection,
        },
        ...(profile.actor_id
          ? [
              {
                label: t("profile:profilePage.followingTab"),
                content: (
                  <FollowListPanel
                    actorId={profile.actor_id}
                    kind="following"
                    onError={onError}
                    isRemoteFedi={profile.actor_type === "fedi"}
                  />
                ),
              },
              {
                label: t("profile:profilePage.followersTab"),
                content: (
                  <FollowListPanel
                    actorId={profile.actor_id}
                    kind="followers"
                    onError={onError}
                    isRemoteFedi={profile.actor_type === "fedi"}
                  />
                ),
              },
            ]
          : []),
      ]
    : [];

  const narrowTabbedSection = narrowTabItems.length > 0 && (
    <>
      <Tabs
        tabs={narrowTabItems.map((item) => item.label)}
        active={narrowTab}
        onChange={setNarrowTab}
        sticky
        top={0}
      />
      {(narrowTabItems[narrowTab] ?? narrowTabItems[0]).content}
    </>
  );

  // 狭幅（スマホ等、右ペインが無い）では中央ペインにピン留め統合タブシートを表示する。
  // 広幅では中央にピン留めのみ、右ペインに（ピン留めを含まない）タブシートを表示する。
  const right = !isNarrow ? tabbedSection : null;

  return (
    <>
      <AppShell
        center={
          <>
            {center}
            {!isNarrow && pinnedSection}
            {listsSection}
            {isNarrow && narrowTabbedSection}
          </>
        }
        right={right}
      />

      <Modal
        open={bridgeModalOpen}
        onClose={() => setBridgeModalOpen(false)}
        title={t("profile:profilePage.bridgeModal.title")}
      >
        <p className={styles.modalText}>
          {t("profile:profilePage.bridgeModal.prefix", {
            protocol:
              profile?.bridge_protocol === "bsky" ? "Bluesky" : "Fediverse",
          })}
          <strong>{t("profile:profilePage.bridgeModal.shadowLabel")}</strong>
          {t("profile:profilePage.bridgeModal.suffix")}
        </p>
        <div className={styles.modalActions}>
          <Link
            to={`/${profile?.bridge_real_handle}`}
            className={styles.modalPrimary}
            onClick={closeBridgeModal}
          >
            {t("profile:profilePage.bridgeModal.goToRealButton")}
          </Link>
          <button
            className={styles.modalSecondary}
            onClick={() => {
              setBridgeModalOpen(false);
              menu.doFollow();
            }}
          >
            {t("profile:profilePage.bridgeModal.followAnywayButton")}
          </button>
        </div>
      </Modal>
      {profile?.actor_id && (
        <ReportModal
          open={menu.reportModalOpen}
          onClose={menu.closeReportModal}
          subjectType="actor"
          subjectActorId={profile.actor_id}
          subjectLabel={`@${profile.username}${profile.domain ? `@${profile.domain}` : ""}`}
        />
      )}

      {profile && (
        <ModerationDialogs
          menu={menu}
          subjectLabel={`@${profile.username}${profile.domain ? `@${profile.domain}` : ""}`}
        />
      )}
      <Modal
        open={menu.blockConfirmOpen}
        onClose={menu.closeBlockConfirm}
        title={t("profile:profilePage.blockConfirmModal.title")}
      >
        <p className={styles.modalText}>
          {t("profile:profilePage.blockConfirmModal.body")}
        </p>
        <div className={styles.modalActions}>
          <button
            className={styles.modalPrimary}
            onClick={menu.confirmBlock}
            disabled={menu.blockActionLoading}
          >
            {t("profile:profilePage.blockConfirmModal.confirmButton")}
          </button>
          <button
            className={styles.modalSecondary}
            onClick={menu.closeBlockConfirm}
          >
            {t("profile:profilePage.blockConfirmModal.cancelButton")}
          </button>
        </div>
      </Modal>
    </>
  );
}
