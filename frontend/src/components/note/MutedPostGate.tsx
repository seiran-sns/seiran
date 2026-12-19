import { ReactNode, useState } from "react";
import { useTranslation } from "react-i18next";
import { Note } from "../../api/client";
import { profileQuery } from "../../lib/format";
import { useRelationship } from "../../stores/userRelationshipStore";
import pendingStyles from "./PendingReferenceIndicator.module.css";

/**
 * `post` の投稿者を閲覧者がミュートしていれば、`children`（`post` の表示）の代わりにボタンだけを
 * 出し、押したら `children` を出す。引用した人の発言やリポストした事実（rail）は出したまま、
 * ミュート相手の中身だけを一段隠すため（引用カード、プロフィールに出るリポストの中身）。
 * ボタンの体裁は未取り込みの参照（`PendingReferenceIndicator`）と揃える。
 * ミュートの状態は画面内の他の操作に追従するよう `userRelationshipStore` を優先し、
 * 未登録ならタイムライン API が付けた `isMuted` を使う。
 */
export default function MutedPostGate({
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
  const isMuted = relationship?.isMuted ?? post.user.isMuted ?? false;
  const [revealed, setRevealed] = useState(false);

  if (!isMuted || revealed) return <>{children}</>;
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
          {t("home:noteCard.mutedPostButton")}
        </button>
      </span>
    </div>
  );
}
