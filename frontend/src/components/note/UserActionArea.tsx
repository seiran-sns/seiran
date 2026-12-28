import type { ReactElement } from "react";
import { useAuth } from "../../contexts/AuthContext";
import { isSelfUser, toRelationshipTarget } from "../../lib/userRelationship";
import UserContextMenu from "./UserContextMenu";
import UserHoverArea from "./UserHoverArea";

interface UserActionAreaProps {
  user: { id: string; username: string; domain?: string };
  /** 右クリックを受ける要素（`onContextMenu` を受け取れる1要素）。 */
  children: ReactElement;
}

/**
 * ユーザーのアイコン・名前に、マウスオーバーのフォロースライドスイッチ（`UserHoverArea`）と
 * 右クリックの対ユーザー操作メニュー（`UserContextMenu`）をまとめて付ける。自分自身には付けない。
 * スイッチ（ボタン）を中に描画するので、リンクの内側ではなく外側に置く。
 */
export default function UserActionArea({ user, children }: UserActionAreaProps) {
  const { user: currentUser } = useAuth();
  const target = toRelationshipTarget({ id: user.id, username: user.username, host: user.domain });
  const isSelf =
    currentUser?.actor_id === user.id || isSelfUser(currentUser, { username: user.username, host: user.domain });

  if (isSelf) return children;
  return (
    <UserHoverArea target={target} isSelf={false}>
      <UserContextMenu target={target}>{children}</UserContextMenu>
    </UserHoverArea>
  );
}
