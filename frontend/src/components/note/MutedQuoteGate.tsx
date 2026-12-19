import { ReactNode, useState } from "react";
import { useTranslation } from "react-i18next";
import { Note } from "../../api/client";
import { profileQuery } from "../../lib/format";
import { useRelationship } from "../../stores/userRelationshipStore";
import pendingStyles from "./PendingReferenceIndicator.module.css";

/**
 * 引用元の投稿者を閲覧者がミュートしていれば、引用カードの代わりにボタンだけを出し、押したら
 * `children`（引用カード）を出す。引用した人の発言は出したまま、ミュート相手の中身だけを
 * 一段隠すため。ボタンの体裁は未取り込みの参照（`PendingReferenceIndicator`）と揃える。
 * ミュートの状態は画面内の他の操作に追従するよう `userRelationshipStore` を優先し、
 * 未登録ならタイムライン API が付けた `isMuted` を使う。
 */
export default function MutedQuoteGate({
  quote,
  wrapClassName,
  children,
}: {
  quote: Note;
  /** ボタンを包む要素のクラス（引用カードと同じ位置に置くための余白）。 */
  wrapClassName?: string;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  const relationship = useRelationship(
    profileQuery(quote.user.username, quote.user.domain),
  );
  const isMuted = relationship?.isMuted ?? quote.user.isMuted ?? false;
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
          {t("home:noteCard.mutedQuoteButton")}
        </button>
      </span>
    </div>
  );
}
