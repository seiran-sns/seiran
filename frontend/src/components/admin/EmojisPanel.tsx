import { ChangeEvent, FormEvent, useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { api, CustomEmoji, DriveFile, EmojiImportStatus, RemoteEmoji, getErrorMessage } from "../../api/client";
import { diffEdits } from "../../lib/editDiff";
import { useCursorPagination } from "../../hooks/useCursorPagination";
import { useInfiniteScrollSentinel } from "../../hooks/useInfiniteScrollSentinel";
import RemoteImg from "../common/RemoteImg";
import EmojiCategoryInput from "./EmojiCategoryInput";
import EmojiImportDialog from "./EmojiImportDialog";
import panel from "../common/Panel.module.css";
import TwemojiText from "../common/TwemojiText";
import styles from "../../pages/Admin.module.css";
import { useBackgroundImports } from "../../contexts/BackgroundImportsContext";

type EmojiTab = "local" | "remote";

const REMOTE_PAGE_SIZE = 100;

export default function EmojisPanel() {
  const { t } = useTranslation();
  const [tab, setTab] = useState<EmojiTab>("local");
  const [emojis, setEmojis] = useState<CustomEmoji[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [busyId, setBusyId] = useState<string | null>(null);
  const [keyword, setKeyword] = useState("");

  // リモート絵文字（#73）
  const [remoteLoading, setRemoteLoading] = useState(false);
  const [remoteError, setRemoteError] = useState("");
  const [remoteKeyword, setRemoteKeyword] = useState("");
  // 入力をデバウンスした、いま一覧に適用しているキーワード。
  const [appliedKeyword, setAppliedKeyword] = useState("");
  const fetchRemotePage = useCallback(
    (cursor: string) => {
      const [lastSeenAt, id] = cursor.split("|");
      return api.admin.listRemoteEmojis({
        keyword: appliedKeyword,
        until: { lastSeenAt, id },
        limit: REMOTE_PAGE_SIZE,
      });
    },
    [appliedKeyword]
  );
  const {
    items: remoteEmojis,
    setItems: setRemoteEmojis,
    hasMore: remoteHasMore,
    setHasMore: setRemoteHasMore,
    loadingMore: remoteLoadingMore,
    loadMore: loadMoreRemote,
  } = useCursorPagination<RemoteEmoji>(
    fetchRemotePage,
    (em) => `${em.lastSeenAt}|${em.id}`,
    REMOTE_PAGE_SIZE,
    (e) => setRemoteError(getErrorMessage(e)),
    undefined,
    `${tab}|${appliedKeyword}`
  );
  const remoteSentinelRef = useInfiniteScrollSentinel<HTMLDivElement>(loadMoreRemote, remoteHasMore);
  const [importTarget, setImportTarget] = useState<RemoteEmoji | null>(null);

  const [shortcode, setShortcode] = useState("");
  const [category, setCategory] = useState("");
  const [tags, setTags] = useState("");
  const [license, setLicense] = useState("");
  const [uploaded, setUploaded] = useState<DriveFile | null>(null);
  const [uploading, setUploading] = useState(false);
  const [creating, setCreating] = useState(false);
  const fileRef = useRef<HTMLInputElement>(null);

  // カテゴリ・タグ・ライセンスのインライン編集（#49, #63）
  const [editId, setEditId] = useState<string | null>(null);
  const [editCategory, setEditCategory] = useState("");
  const [editTags, setEditTags] = useState("");
  const [editLicense, setEditLicense] = useState("");

  // Misskey 形式 ZIP のインポート（#50）・エクスポート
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

  /** 空白・カンマ区切りの文字列をタグ配列に変換する（重複・空要素はバックエンドでも正規化）。 */
  function parseTags(s: string): string[] {
    return s
      .split(/[\s,]+/)
      .map((t) => t.trim())
      .filter(Boolean);
  }

  function load() {
    setLoading(true);
    setError("");
    api.admin
      .listEmojis()
      .then(setEmojis)
      .catch((e) => setError(getErrorMessage(e)))
      .finally(() => setLoading(false));
  }

  useEffect(load, []);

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
        if (status.status !== "preparing" && status.status !== "running") load();
      } catch {
        // 一時的な失敗は次の周期で取り直す
      }
    }, 1500);
    return () => clearInterval(timer);
  }, [importActive]);

  useEffect(() => {
    const timer = setTimeout(() => setAppliedKeyword(remoteKeyword.trim()), 300);
    return () => clearTimeout(timer);
  }, [remoteKeyword]);

  // リモートタブを開いたとき、およびキーワードが変わったときに先頭から取り直す。
  // 前の取得は中断する（遅れて届いた古い検索結果で一覧を上書きしないため）。
  useEffect(() => {
    if (tab !== "remote") return;
    const controller = new AbortController();
    setRemoteLoading(true);
    setRemoteError("");
    api.admin
      .listRemoteEmojis({ keyword: appliedKeyword, limit: REMOTE_PAGE_SIZE }, controller.signal)
      .then((rows) => {
        if (controller.signal.aborted) return;
        setRemoteEmojis(rows);
        setRemoteHasMore(rows.length === REMOTE_PAGE_SIZE);
      })
      .catch((e) => {
        if (controller.signal.aborted) return;
        setRemoteEmojis([]);
        setRemoteHasMore(false);
        setRemoteError(getErrorMessage(e));
      })
      .finally(() => {
        if (!controller.signal.aborted) setRemoteLoading(false);
      });
    return () => controller.abort();
  }, [tab, appliedKeyword, setRemoteEmojis, setRemoteHasMore]);

  const filteredEmojis = emojis.filter((em) => {
    // `\s` は全角スペースも含む。空白区切りの単語すべてに一致するものだけ残す。
    const words = keyword.toLowerCase().split(/\s+/).filter(Boolean);
    const targets = [em.shortcode, ...em.tags].map((s) => s.toLowerCase());
    return words.every((word) => targets.some((s) => s.includes(word)));
  });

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
      setShortcode("");
      setCategory("");
      setTags("");
      setLicense("");
      setUploaded(null);
      load();
    } catch (err) {
      setError(getErrorMessage(err));
    } finally {
      setCreating(false);
    }
  }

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
      load();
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

  function startEdit(em: CustomEmoji) {
    setEditId(em.id);
    setEditCategory(em.category ?? "");
    setEditTags(em.tags.join(" "));
    setEditLicense(em.license ?? "");
    setError("");
  }

  async function saveEdit(em: CustomEmoji) {
    setBusyId(em.id);
    setError("");
    try {
      // 編集を始めた時点（一覧を読み込んだ時点）の値から変えた項目だけを差分で送る
      await api.admin.updateEmoji(
        em.id,
        diffEdits(
          { category: em.category ?? "", tags: em.tags, license: em.license ?? "" },
          { category: editCategory.trim(), tags: parseTags(editTags), license: editLicense.trim() },
        ),
      );
      setEditId(null);
      load();
    } catch (err) {
      setError(getErrorMessage(err));
    } finally {
      setBusyId(null);
    }
  }

  async function remove(em: CustomEmoji) {
    if (!confirm(t("admin:emojisPanel.deleteConfirm", { shortcode: em.shortcode }))) return;
    setBusyId(em.id);
    setError("");
    try {
      await api.admin.deleteEmoji(em.id);
      load();
    } catch (err) {
      setError(getErrorMessage(err));
    } finally {
      setBusyId(null);
    }
  }

  if (loading) return <p className={panel.message}>{t("common:loading")}</p>;

  return (
    <div className={styles.body}>
      <h2 className={styles.sectionTitle}>{t("admin:emojisPanel.title")}</h2>

      <div className={styles.actions} style={{ marginBottom: 12 }}>
        <button
          type="button"
          className={tab === "local" ? styles.btn : styles.btnGhost}
          onClick={() => setTab("local")}
        >
          {t("admin:emojisPanel.localTab")}
        </button>
        <button
          type="button"
          className={tab === "remote" ? styles.btn : styles.btnGhost}
          onClick={() => setTab("remote")}
        >
          {t("admin:emojisPanel.remoteTab")}
        </button>
      </div>

      {tab === "local" ? (
        <>
          {error && <p className={styles.error}>{error}</p>}

          {/* Misskey 形式 ZIP のインポート（#50）・エクスポート */}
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

          <input
            className={styles.input}
            style={{ marginBottom: 12, width: "100%" }}
            value={keyword}
            onChange={(e) => setKeyword(e.target.value)}
            placeholder={t("admin:emojisPanel.searchPlaceholder")}
          />

          <div className={styles.card}>
            {filteredEmojis.length === 0 && <p className={panel.message}>{t("admin:emojisPanel.emptyMessage")}</p>}
            {filteredEmojis.map((em) => (
              <div key={em.id} className={styles.row}>
                {em.url && <img src={em.url} alt={em.shortcode} style={{ height: 28, width: 28, objectFit: "contain" }} />}
                <div className={styles.grow}>
                  <div className={styles.primaryText}>:{em.shortcode}:</div>
                  {editId === em.id ? (
                    <div className={styles.actions} style={{ marginTop: 6, flexDirection: "column", alignItems: "stretch" }}>
                      <label className={styles.label}>
                        {t("admin:emojisPanel.categoryLabel")}
                        <EmojiCategoryInput value={editCategory} onChange={setEditCategory} emojis={emojis} />
                      </label>
                      <label className={styles.label}>
                        {t("admin:emojisPanel.tagsLabel")}
                        <input
                          className={styles.input}
                          value={editTags}
                          onChange={(e) => setEditTags(e.target.value)}
                        />
                      </label>
                      <label className={styles.label}>
                        {t("admin:emojisPanel.licenseLabel")}
                        <textarea
                          className={styles.input}
                          rows={4}
                          value={editLicense}
                          onChange={(e) => setEditLicense(e.target.value)}
                        />
                      </label>
                      <div className={styles.actions}>
                        <button className={styles.btn} disabled={busyId === em.id} onClick={() => saveEdit(em)}>
                          {t("common:save")}
                        </button>
                        <button className={styles.btnGhost} onClick={() => setEditId(null)}>
                          {t("common:cancel")}
                        </button>
                      </div>
                    </div>
                  ) : (
                    <>
                      {em.category && <div className={styles.subText}>{em.category}</div>}
                      {em.tags.length > 0 && <div className={styles.subText}><TwemojiText text={`🏷 ${em.tags.join(" / ")}`} /></div>}
                      {em.license && <div className={styles.subText}><TwemojiText text={`📄 ${em.license}`} /></div>}
                    </>
                  )}
                </div>
                {editId !== em.id && (
                  <button className={styles.btnGhost} disabled={busyId === em.id} onClick={() => startEdit(em)}>
                    {t("admin:emojisPanel.editButton")}
                  </button>
                )}
                <button className={styles.btnDanger} disabled={busyId === em.id} onClick={() => remove(em)}>
                  {t("common:delete")}
                </button>
              </div>
            ))}
          </div>
        </>
      ) : (
        <>
          {remoteError && <p className={styles.error}>{remoteError}</p>}
          <input
            className={styles.input}
            style={{ marginBottom: 12, width: "100%" }}
            value={remoteKeyword}
            onChange={(e) => setRemoteKeyword(e.target.value)}
            placeholder={t("admin:emojisPanel.searchPlaceholder")}
          />
          <div className={styles.card}>
            {remoteLoading ? (
              <p className={panel.message}>{t("common:loading")}</p>
            ) : remoteEmojis.length === 0 ? (
              <p className={panel.message}>{t("admin:emojisPanel.remoteEmptyMessage")}</p>
            ) : (
              remoteEmojis.map((em) => (
                <div key={em.id} className={styles.row}>
                  <RemoteImg
                    src={em.imageUrl}
                    alt={em.shortcode}
                    loading="lazy"
                    style={{ height: 28, width: 28, objectFit: "contain" }}
                  />
                  <div className={styles.grow}>
                    <div className={styles.primaryText}>:{em.shortcode}:</div>
                    <div className={styles.subText}>{em.domain}</div>
                    {em.tags.length > 0 && <div className={styles.subText}><TwemojiText text={`🏷 ${em.tags.join(" / ")}`} /></div>}
                    {em.license && <div className={styles.subText}><TwemojiText text={`📄 ${em.license}`} /></div>}
                  </div>
                  <button className={styles.btn} onClick={() => setImportTarget(em)}>
                    {t("admin:emojisPanel.remoteImportButton")}
                  </button>
                </div>
              ))
            )}
          </div>
          {!remoteLoading && remoteEmojis.length > 0 && remoteHasMore && (
            <div ref={remoteSentinelRef} className={styles.sentinel}>
              {remoteLoadingMore ? t("common:loading") : ""}
            </div>
          )}
        </>
      )}

      {importTarget && (
        <EmojiImportDialog
          open
          onClose={() => setImportTarget(null)}
          shortcode={importTarget.shortcode}
          imageUrl={importTarget.imageUrl}
          sourceLabel={importTarget.domain}
          initialTags={importTarget.tags}
          initialLicense={importTarget.license}
          onImported={() => {
            // `load` は読み込み中の表示に切り替えてリモート一覧のスクロール位置を失わせるので、
            // ローカル一覧だけを裏で取り直す。
            api.admin.listEmojis().then(setEmojis).catch((e) => setError(getErrorMessage(e)));
          }}
        />
      )}
    </div>
  );
}
