import type { ReactElement } from "react";
import { Link } from "react-router-dom";
import { useAuth } from "../../contexts/AuthContext";
import { profilePath } from "../../lib/format";
import { isSelfUser, toRelationshipTarget } from "../../lib/userRelationship";
import DisplayName from "../common/DisplayName";
import listStyles from "../right/FollowListPanel.module.css";
import Avatar from "./Avatar";
import UserContextMenu from "./UserContextMenu";
import UserHoverArea from "./UserHoverArea";

export interface UserListRowProps {
  /** ローカルDBに無いアクター（未登録のリモートユーザー）は省略する。フォロー・各種操作の対象にできないので、
   * スイッチとメニューを出さずプロフィールへのリンクだけにする。 */
  actorId?: string;
  username: string;
  domain?: string;
  displayName?: string;
  avatarUrl?: string;
  emojis?: Record<string, string>;
  /** 表示名の下に出すID文字列。 */
  acct: string;
}

/**
 * ユーザー一覧（検索結果・フォロー中・フォロワー）の1行。通知・リアクション履歴のアイテムと同じく、
 * アイコンと表示名のそれぞれにフォロースライドスイッチ（`UserHoverArea`）と対ユーザー操作メニュー
 * （`UserContextMenu`）を付ける。行全体を `<a>` にすると中にスイッチ（ボタン）を置けないため、
 * リンクはアイコンと表示名に分ける。
 */
export default function UserListRow({ actorId, username, domain, displayName, avatarUrl, emojis, acct }: UserListRowProps) {
  const { user: currentUser } = useAuth();
  const to = profilePath(username, domain);
  const isSelf = isSelfUser(currentUser, { username, host: domain });
  const hoverTarget = { username, domain };
  const relationshipTarget = actorId ? toRelationshipTarget({ id: actorId, username, host: domain }) : null;

  const wrap = (link: ReactElement) =>
    relationshipTarget ? (
      <UserHoverArea target={hoverTarget} isSelf={isSelf}>
        <UserContextMenu target={relationshipTarget}>{link}</UserContextMenu>
      </UserHoverArea>
    ) : (
      link
    );

  return (
    <div className={listStyles.row}>
      {wrap(
        <Link to={to}>
          <Avatar url={avatarUrl} name={displayName || username} size={40} />
        </Link>,
      )}
      {wrap(
        <Link to={to} className={listStyles.names}>
          <span className={listStyles.displayName}>
            <DisplayName name={displayName} fallback={username} emojis={emojis} />
          </span>
          <span className={listStyles.acct}>{acct}</span>
        </Link>,
      )}
    </div>
  );
}
