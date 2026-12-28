import { ChangeEvent, FormEvent, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { api, CustomEmoji, DriveFile, getErrorMessage } from "../../api/client";
import { useToast } from "../../contexts/ToastContext";
import { parseTags } from "../../lib/emojiTags";
import EmojiCategoryInput from "./EmojiCategoryInput";
import styles from "../../pages/Admin.module.css";

interface AddEmojiTabProps {
  /** 登録済みの絵文字（カテゴリの入力候補用）。 */
  emojis: CustomEmoji[];
  onAdded: () => void;
}

/** 絵文字管理の「追加」: 画像を1枚アップロードしてカスタム絵文字を登録する。 */
export default function AddEmojiTab({ emojis, onAdded }: AddEmojiTabProps) {
  const { t } = useTranslation();
  const { showSuccess } = useToast();
  const [error, setError] = useState("");
  const [shortcode, setShortcode] = useState("");
  const [category, setCategory] = useState("");
  const [tags, setTags] = useState("");
  const [license, setLicense] = useState("");
  const [uploaded, setUploaded] = useState<DriveFile | null>(null);
  const [uploading, setUploading] = useState(false);
  const [creating, setCreating] = useState(false);
  const fileRef = useRef<HTMLInputElement>(null);

  async function onFile(e: ChangeEvent<HTMLInputElement>) {
    const file = e.target.files?.[0];
    if (!file) return;
    e.target.value = "";
    setUploading(true);
    setError("");
    try {
      setUploaded(await api.media.upload(file, "emoji"));
    } catch (err) {
      setError(getErrorMessage(err));
    } finally {
      setUploading(false);
    }
  }

  async function create(e: FormEvent) {
    e.preventDefault();
    if (!uploaded || !shortcode.trim()) return;
    setCreating(true);
    setError("");
    try {
      await api.admin.createEmoji({
        shortcode: shortcode.trim(),
        media_file_id: uploaded.id,
        category: category.trim() || undefined,
        tags: parseTags(tags),
        license: license.trim() || undefined,
      });
      showSuccess(t("admin:emojisPanel.addedMessage", { shortcode: shortcode.trim() }));
      setShortcode("");
      setCategory("");
      setTags("");
      setLicense("");
      setUploaded(null);
      onAdded();
    } catch (err) {
      setError(getErrorMessage(err));
    } finally {
      setCreating(false);
    }
  }

  return (
    <>
      {error && <p className={styles.error}>{error}</p>}
      <form className={styles.card} onSubmit={create}>
        <div className={styles.actions} style={{ marginBottom: 12 }}>
          <input ref={fileRef} type="file" accept="image/*" style={{ display: "none" }} onChange={onFile} />
          <button type="button" className={styles.btnGhost} onClick={() => fileRef.current?.click()} disabled={uploading}>
            {uploading
              ? t("admin:emojisPanel.uploading")
              : uploaded
                ? t("admin:emojisPanel.changeImageButton")
                : t("admin:emojisPanel.selectImageButton")}
          </button>
          {uploaded && <img src={uploaded.url} alt="" style={{ height: 32, borderRadius: 4 }} />}
        </div>
        <label className={styles.label}>
          {t("admin:emojisPanel.shortcodeLabel")}
          <input
            className={styles.input}
            value={shortcode}
            onChange={(e) => setShortcode(e.target.value)}
            placeholder="party_parrot"
            pattern="[A-Za-z0-9_]+"
            required
          />
        </label>
        <label className={styles.label}>
          {t("admin:emojisPanel.categoryLabel")}
          <EmojiCategoryInput value={category} onChange={setCategory} emojis={emojis} />
        </label>
        <label className={styles.label}>
          {t("admin:emojisPanel.tagsLabel")}
          <input
            className={styles.input}
            value={tags}
            onChange={(e) => setTags(e.target.value)}
          />
        </label>
        <label className={styles.label}>
          {t("admin:emojisPanel.licenseLabel")}
          <textarea
            className={styles.input}
            rows={4}
            value={license}
            onChange={(e) => setLicense(e.target.value)}
          />
        </label>
        <button className={styles.btn} type="submit" disabled={creating || !uploaded || !shortcode.trim()}>
          {creating ? t("admin:emojisPanel.creating") : t("admin:emojisPanel.addButton")}
        </button>
      </form>
    </>
  );
}
