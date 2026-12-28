import { useId, useMemo } from "react";
import type { CustomEmoji } from "../../api/client";
import styles from "../../pages/Admin.module.css";

interface EmojiCategoryInputProps {
  value: string;
  onChange: (value: string) => void;
  /** 登録済みのカスタム絵文字。使われているカテゴリを入力候補に出す。 */
  emojis: CustomEmoji[];
}

/** 絵文字のカテゴリの入力欄。既存カテゴリを候補に出すが、新しい名前も自由に入力できる。 */
export default function EmojiCategoryInput({ value, onChange, emojis }: EmojiCategoryInputProps) {
  const listId = useId();
  const categories = useMemo(() => {
    const names = emojis.map((e) => e.category?.trim()).filter((c): c is string => !!c);
    return [...new Set(names)].sort((a, b) => a.localeCompare(b));
  }, [emojis]);

  return (
    <>
      <input
        className={styles.input}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        list={listId}
        maxLength={100}
        autoComplete="off"
      />
      <datalist id={listId}>
        {categories.map((c) => (
          <option key={c} value={c} />
        ))}
      </datalist>
    </>
  );
}
