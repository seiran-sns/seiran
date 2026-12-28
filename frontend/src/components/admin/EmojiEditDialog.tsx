import { FormEvent, useState } from "react";
import { useTranslation } from "react-i18next";
import { api, CustomEmoji, getErrorMessage } from "../../api/client";
import { diffEdits } from "../../lib/editDiff";
import { parseTags } from "../../lib/emojiTags";
import Modal from "../common/Modal";
import EmojiCategoryInput from "./EmojiCategoryInput";
import styles from "../../pages/Admin.module.css";

interface EmojiEditDialogProps {
  emoji: CustomEmoji;
  /** 登録済みの絵文字（カテゴリの入力候補用）。 */
  emojis: CustomEmoji[];
  onClose: () => void;
  onSaved: (saved: CustomEmoji) => void;
  onDelete: (emoji: CustomEmoji) => void;
}

/** 登録済みのカスタム絵文字のカテゴリ・タグ・ライセンスを編集するダイアログ。 */
export default function EmojiEditDialog({ emoji, emojis, onClose, onSaved, onDelete }: EmojiEditDialogProps) {
  const { t } = useTranslation();
  // 開いた時点の値。一覧が裏で取り直されても、差分の基準は入力欄に読み込んだ値のままにする。
  const [base] = useState(() => ({
    category: emoji.category ?? "",
    tags: emoji.tags,
    license: emoji.license ?? "",
  }));
  const [category, setCategory] = useState(base.category);
  const [tags, setTags] = useState(base.tags.join(" "));
  const [license, setLicense] = useState(base.license);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");

  async function save(e: FormEvent) {
    e.preventDefault();
    setSaving(true);
    setError("");
    try {
      onSaved(
        await api.admin.updateEmoji(
          emoji.id,
          diffEdits(base, { category: category.trim(), tags: parseTags(tags), license: license.trim() }),
        ),
      );
    } catch (err) {
      setError(getErrorMessage(err));
      setSaving(false);
    }
  }

  return (
    <Modal open onClose={onClose} title={t("admin:emojisPanel.editTitle")}>
      <form onSubmit={save}>
        {error && <p className={styles.error}>{error}</p>}
        <div className={styles.actions} style={{ marginBottom: 12 }}>
          {emoji.url && <img src={emoji.url} alt="" style={{ height: 48, maxWidth: 200, objectFit: "contain" }} />}
          <div className={styles.primaryText}>:{emoji.shortcode}:</div>
        </div>
        <label className={styles.label}>
          {t("admin:emojisPanel.categoryLabel")}
          <EmojiCategoryInput value={category} onChange={setCategory} emojis={emojis} />
        </label>
        <label className={styles.label}>
          {t("admin:emojisPanel.tagsLabel")}
          <input className={styles.input} value={tags} onChange={(e) => setTags(e.target.value)} />
        </label>
        <label className={styles.label}>
          {t("admin:emojisPanel.licenseLabel")}
          <textarea className={styles.input} rows={4} value={license} onChange={(e) => setLicense(e.target.value)} />
        </label>
        <div className={styles.actions}>
          <button className={styles.btn} type="submit" disabled={saving}>
            {t("common:save")}
          </button>
          <button className={styles.btnGhost} type="button" onClick={onClose}>
            {t("common:cancel")}
          </button>
          {/* 右クリックの無い端末からも削除できるようにする。 */}
          <button
            className={styles.btnDanger}
            style={{ marginLeft: "auto" }}
            type="button"
            disabled={saving}
            onClick={() => onDelete(emoji)}
          >
            {t("common:delete")}
          </button>
        </div>
      </form>
    </Modal>
  );
}
