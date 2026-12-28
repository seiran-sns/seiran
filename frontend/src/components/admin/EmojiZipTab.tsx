import { ChangeEvent, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { api, EmojiImportStatus, getErrorMessage } from "../../api/client";
import { useBackgroundImports } from "../../contexts/BackgroundImportsContext";
import styles from "../../pages/Admin.module.css";

interface EmojiZipTabProps {
  /** 取り込みが終わった（中止した）とき。描画のたびに変わらない関数を渡す。 */
  onImported: () => void;
}

/** 絵文字管理の「インポート・エクスポート」: Misskey 形式 ZIP（#50）。 */
export default function EmojiZipTab({ onImported }: EmojiZipTabProps) {
  const { t } = useTranslation();
  const importFileRef = useRef<HTMLInputElement>(null);
  const [uploadingZip, setUploadingZip] = useState(false);
  const [importStatus, setImportStatus] = useState<EmojiImportStatus | null>(null);
  // 取り直した進捗をメニュー・タブの明滅ドットにもすぐ反映する。
  const { reportEmojiImportStatus } = useBackgroundImports();
  useEffect(() => {
    if (importStatus) reportEmojiImportStatus(importStatus.status);
  }, [importStatus, reportEmojiImportStatus]);
  const [importError, setImportError] = useState("");
  const [cancellingImport, setCancellingImport] = useState(false);
  const [exporting, setExporting] = useState(false);
  const importActive =
    importStatus?.status === "preparing" || importStatus?.status === "running";

  // インポートの進捗はサーバー側（DB）にあるので、画面を開き直しても続きから見える。
  useEffect(() => {
    api.admin.getEmojiImportStatus().then(setImportStatus).catch(() => {});
  }, []);

  useEffect(() => {
    if (!importActive) return;
    const timer = setInterval(async () => {
      try {
        const status = await api.admin.getEmojiImportStatus();
        setImportStatus(status);
        if (status.status !== "preparing" && status.status !== "running") onImported();
      } catch {
        // 一時的な失敗は次の周期で取り直す
      }
    }, 1500);
    return () => clearInterval(timer);
  }, [importActive, onImported]);

  async function onImportFile(e: ChangeEvent<HTMLInputElement>) {
    const file = e.target.files?.[0];
    if (!file) return;
    e.target.value = "";
    setUploadingZip(true);
    setImportError("");
    try {
      await api.admin.importEmojis(file);
      setImportStatus(await api.admin.getEmojiImportStatus());
    } catch (err) {
      setImportError(getErrorMessage(err));
    } finally {
      setUploadingZip(false);
    }
  }

  async function cancelImport() {
    setCancellingImport(true);
    setImportError("");
    try {
      await api.admin.cancelEmojiImport();
      setImportStatus(await api.admin.getEmojiImportStatus());
      onImported();
    } catch (err) {
      setImportError(getErrorMessage(err));
    } finally {
      setCancellingImport(false);
    }
  }

  async function exportZip() {
    setExporting(true);
    setImportError("");
    try {
      const { url } = await api.admin.issueEmojiExportUrl();
      // ブラウザ標準のダウンロードで開き、ZIP をメモリに溜めずにディスクへ書かせる。
      const a = document.createElement("a");
      a.href = url;
      a.rel = "noopener";
      document.body.appendChild(a);
      a.click();
      a.remove();
    } catch (err) {
      setImportError(getErrorMessage(err));
    } finally {
      setExporting(false);
    }
  }

  function reasonText(reason: string | undefined): string {
    const key = `admin:emojisPanel.importReasons.${reason ?? "unknown"}`;
    return t(key, { defaultValue: t("admin:emojisPanel.importReasons.unknown") });
  }

  function importHeadline(st: EmojiImportStatus): string {
    switch (st.status) {
      case "preparing":
        return t("admin:emojisPanel.importPreparing");
      case "running":
        return t("admin:emojisPanel.importRunning", { processed: st.processed, total: st.total ?? 0 });
      case "completed":
        return t("admin:emojisPanel.importDone");
      case "cancelled":
        return t("admin:emojisPanel.importCancelled");
      case "failed":
        return t("admin:emojisPanel.importFailed", { reason: reasonText(st.errorReason) });
      default:
        return "";
    }
  }

  return (
    <div className={styles.card}>
      <div style={{ fontWeight: 600, marginBottom: 8 }}>{t("admin:emojisPanel.importTitle")}</div>
      <input
        ref={importFileRef}
        type="file"
        accept=".zip"
        style={{ display: "none" }}
        onChange={onImportFile}
      />
      <div className={styles.actions}>
        <button
          type="button"
          className={styles.btnGhost}
          onClick={() => importFileRef.current?.click()}
          disabled={uploadingZip || importActive}
        >
          {uploadingZip ? t("admin:emojisPanel.importUploading") : t("admin:emojisPanel.selectZipButton")}
        </button>
        {importActive && (
          <button
            type="button"
            className={styles.btnGhost}
            onClick={cancelImport}
            disabled={cancellingImport}
          >
            {t("admin:emojisPanel.importCancelButton")}
          </button>
        )}
        <button type="button" className={styles.btnGhost} onClick={exportZip} disabled={exporting}>
          {t("admin:emojisPanel.exportButton")}
        </button>
      </div>
      {importError && <p className={styles.error} style={{ marginTop: 8 }}>{importError}</p>}
      {importStatus && importStatus.status !== "idle" && (
        <div style={{ marginTop: 8, fontSize: 13, color: "var(--color-text-sub, #666)" }}>
          <div>{importHeadline(importStatus)}</div>
          {importStatus.status === "running" && importStatus.total != null && importStatus.total > 0 && (
            <progress
              value={importStatus.processed}
              max={importStatus.total}
              style={{ width: "100%", marginTop: 4 }}
            />
          )}
          {importStatus.status === "failed" && importStatus.errorDetail && (
            <div>{importStatus.errorDetail}</div>
          )}
          {importStatus.total != null && (
            <div>
              {t("admin:emojisPanel.importStats", {
                imported: importStatus.imported,
                skipped: importStatus.skipped,
                failed: importStatus.failed,
                total: importStatus.total,
              })}
            </div>
          )}
          {importStatus.problems.length > 0 && (
            <ul style={{ margin: "4px 0 0", paddingLeft: 16 }}>
              {importStatus.problems.slice(0, 10).map((pr, i) => (
                <li
                  key={i}
                  style={pr.status === "failed" ? { color: "var(--color-danger, #c00)" } : undefined}
                >
                  :{pr.shortcode}: {reasonText(pr.reason)}
                  {pr.detail ? ` (${pr.detail})` : ""}
                </li>
              ))}
              {importStatus.problems.length > 10 && (
                <li>{t("admin:emojisPanel.importMoreErrors", { count: importStatus.problems.length - 10 })}</li>
              )}
            </ul>
          )}
        </div>
      )}
    </div>
  );
}
