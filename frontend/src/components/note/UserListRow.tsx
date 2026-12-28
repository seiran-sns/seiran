import type { ReactElement, ReactNode } from "react";
import { Link } from "react-router-dom";
import { profilePath } from "../../lib/format";
import DisplayName from "../common/DisplayName";
import listStyles from "../right/FollowListPanel.module.css";
import Avatar from "./Avatar";
import UserActionArea from "./UserActionArea";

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
  /** 行の右端に出す操作（承認待ちの承認・拒否ボタン等）。 */
  actions?: ReactNode;
}

/**
 * ユーザー一覧（検索結果・フォロー中・フォロワー）の1行。通知・リアクション履歴のアイテムと同じく、
 * アイコンと表示名のそれぞれにフォロースライドスイッチと対ユーザー操作メニュー
 * （`UserActionArea`）を付ける。行全体を `<a>` にすると中にスイッチ（ボタン）を置けないため、
 * リンクはアイコンと表示名に分ける。
 */
export default function UserListRow({ actorId, username, domain, displayName, avatarUrl, emojis, acct, actions }: UserListRowProps) {
  const to = profilePath(username, domain);

  const wrap = (link: ReactElement) =>
    actorId ? <UserActionArea user={{ id: actorId, username, domain }}>{link}</UserActionArea> : link;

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
      {actions}
    </div>
  );
}
