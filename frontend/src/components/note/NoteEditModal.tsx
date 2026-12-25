import { useState } from "react";
import { useTranslation } from "react-i18next";
import { api, getErrorMessage } from "../../api/client";
import { applyNoteEdit } from "../../stores/noteEditStore";
import Modal from "../common/Modal";
import ComposerEditor from "./ComposerEditor";
import styles from "./NoteEditModal.module.css";

interface NoteEditModalProps {
  noteId: string;
  /** 編集前の本文。 */
  source: string;
  federateToBsky?: boolean;
  onClose: () => void;
}

/** 自分の投稿の本文を編集するダイアログ。 */
export default function NoteEditModal({
  noteId,
  source,
  federateToBsky,
  onClose,
}: NoteEditModalProps) {
  const { t } = useTranslation();
  const [text, setText] = useState(source);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const canSave = !saving && text !== source && text.trim() !== "";

  async function save() {
    if (!canSave) return;
    setSaving(true);
    setError(null);
    try {
      applyNoteEdit(await api.notes.edit(noteId, text));
      onClose();
    } catch (err) {
      setError(getErrorMessage(err));
      setSaving(false);
    }
  }

  return (
    <Modal open onClose={onClose} title={t("home:noteCard.editModal.title")}>
      <p className={styles.guide}>{t("home:noteCard.editModal.guide")}</p>
      <div className={styles.editor}>
        <ComposerEditor
          value={text}
          onChange={setText}
          onSubmitShortcut={() => void save()}
          onImagePaste={() => setError(t("home:noteCard.editModal.textOnly"))}
          placeholder=""
          autoFocus
          federateToBsky={federateToBsky}
        />
      </div>
      {error && (
        <p className={styles.error} role="alert">
          {error}
        </p>
      )}
      <div className={styles.actions}>
        <button className={styles.secondary} onClick={onClose}>
          {t("common:cancel")}
        </button>
        <button className={styles.primary} onClick={() => void save()} disabled={!canSave}>
          {t("home:noteCard.editModal.saveButton")}
        </button>
      </div>
    </Modal>
  );
}
