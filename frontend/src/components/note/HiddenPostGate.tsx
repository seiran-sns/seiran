import { ReactNode, useState } from "react";
import { useTranslation } from "react-i18next";
import { Note } from "../../api/client";
import { profileQuery } from "../../lib/format";
import { useRelationship } from "../../stores/userRelationshipStore";
import pendingStyles from "./PendingReferenceIndicator.module.css";

/**
 * `post` の投稿者を閲覧者がミュート・ブロックしている（または相手からブロックされている）なら、`children`（`post` の表示）の代わりにボタンだけを
 * 出し、押したら `children` を出す。引用した人の発言やリポストした事実（rail）は出したまま、
 * その相手の中身だけを一段隠すため（引用カード、プロフィールに出るリポストの中身）。
 * ボタンの体裁は未取り込みの参照（`PendingReferenceIndicator`）と揃える。
 * ブロックはミュートの上位なので同じ扱いにし、文言だけ分ける。関係は画面内の他の操作に追従するよう `userRelationshipStore` を優先し、
 * 未登録ならタイムライン API が付けた `isMuted` 等を使う。
 */
export default function HiddenPostGate({
  post,
  wrapClassName,
  children,
}: {
  post: Note;
  /** ボタンを包む要素のクラス（中身と同じ位置に置くための余白）。 */
  wrapClassName?: string;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  const relationship = useRelationship(
    profileQuery(post.user.username, post.user.domain),
  );
  const isBlocking = relationship?.isBlocking ?? post.user.isBlocking ?? false;
  const isBlockedBy = relationship?.isBlockedBy ?? post.user.isBlockedBy ?? false;
  const isMuted = relationship?.isMuted ?? post.user.isMuted ?? false;
  const [revealed, setRevealed] = useState(false);

  const label = isBlocking
    ? t("home:noteCard.blockingPostButton")
    : isBlockedBy
      ? t("home:noteCard.blockedByPostButton")
      : isMuted
        ? t("home:noteCard.mutedPostButton")
        : null;
  if (label === null || revealed) return <>{children}</>;
  return (
    <div className={wrapClassName}>
      <span
        className={pendingStyles.notice}
        onClick={(e) => e.stopPropagation()}
      >
        <button
          type="button"
          className={pendingStyles.importButton}
          onClick={(e) => {
            e.preventDefault();
            e.stopPropagation();
            setRevealed(true);
          }}
        >
          {label}
        </button>
      </span>
    </div>
  );
}
