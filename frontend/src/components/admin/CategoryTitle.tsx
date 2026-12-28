import { FormEvent, useState } from "react";
import { useTranslation } from "react-i18next";
import styles from "./LocalEmojisTab.module.css";

interface CategoryTitleProps {
  name: string;
  /** 編集を始めた時点の名前と絵文字を控える。保存時に、別の画面の変更と重なっていないかの基準にする。 */
  onStart: () => string[];
  /** 改名する。取りやめた・失敗したら false（入力を残す）。 */
  onRename: (from: string, to: string, emojiIds: string[]) => Promise<boolean>;
}

/** カテゴリ名の見出し。クリックすると入力欄に変わり、その場で改名できる。 */
export default function CategoryTitle({ name, onStart, onRename }: CategoryTitleProps) {
  const { t } = useTranslation();
  const [editing, setEditing] = useState<{ from: string; ids: string[]; value: string } | null>(null);
  const [saving, setSaving] = useState(false);

  if (!editing) {
    return (
      <button
        type="button"
        className={styles.titleButton}
        title={t("admin:emojisPanel.renameCategoryTitle")}
        onClick={() => setEditing({ from: name, ids: onStart(), value: name })}
      >
        {name}
      </button>
    );
  }

  const to = editing.value.trim();

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (!editing || !to) return;
    if (to === editing.from) {
      setEditing(null);
      return;
    }
    setSaving(true);
    const done = await onRename(editing.from, to, editing.ids);
    setSaving(false);
    if (done) setEditing(null);
  }

  return (
    <form className={styles.titleForm} onSubmit={submit}>
      <input
        className={styles.titleInput}
        aria-label={t("admin:emojisPanel.renameCategoryTitle")}
        value={editing.value}
        maxLength={100}
        autoFocus
        onFocus={(e) => e.target.select()}
        onChange={(e) => setEditing({ ...editing, value: e.target.value })}
        onKeyDown={(e) => {
          // 変換の取り消しの Esc では閉じない。
          if (e.key === "Escape" && !e.nativeEvent.isComposing) setEditing(null);
        }}
      />
      <button type="submit" className={styles.titleAction} disabled={saving || !to}>
        {t("common:save")}
      </button>
      <button type="button" className={styles.titleAction} onClick={() => setEditing(null)}>
        {t("common:cancel")}
      </button>
    </form>
  );
}
