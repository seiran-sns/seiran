import { useTranslation } from "react-i18next";
import { CustomEmoji } from "../../api/client";
import TwemojiText from "../common/TwemojiText";
import styles from "./LocalEmojisTab.module.css";

/** 右ペインに出す、カスタム絵文字1件の登録内容。 */
export default function EmojiDetail({ emoji }: { emoji: CustomEmoji }) {
  const { t, i18n } = useTranslation();
  const rows: [string, string | null | undefined][] = [
    ["category", emoji.category],
    ["tags", emoji.tags.join(" / ")],
    ["license", emoji.license],
    ["size", emoji.width && emoji.height ? `${emoji.width} × ${emoji.height}` : null],
    ["createdAt", new Date(emoji.created_at).toLocaleString(i18n.language)],
  ];
  return (
    <div className={styles.detail}>
      {emoji.url && <img key={emoji.id} className={styles.detailImg} src={emoji.url} alt={emoji.shortcode} />}
      <div className={styles.detailCode}>:{emoji.shortcode}:</div>
      <dl className={styles.detailList}>
        {rows.map(([key, value]) => (
          <div key={key}>
            <dt>{t(`admin:emojisPanel.detail.${key}`)}</dt>
            <dd>{value ? <TwemojiText text={value} /> : t("admin:emojisPanel.detail.none")}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}
