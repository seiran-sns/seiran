import { cloneElement, isValidElement, MouseEvent as ReactMouseEvent, ReactElement, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import { api, RemoteEmoji, getErrorMessage } from "../../api/client";
import { useAuth } from "../../contexts/AuthContext";
import { fetchCustomEmojiShortcodes } from "../../lib/customEmojis";
import { getAdminTopics } from "../../lib/roles";
import EmojiImportDialog from "../admin/EmojiImportDialog";
import styles from "./EmojiContextMenu.module.css";

interface EmojiContextMenuProps {
  shortcode: string;
  imageUrl: string;
  /** 絵文字の提供元サーバー（リアクションの `:shortcode@host:` の host）。分からなければ省略。 */
  host?: string | null;
  children: ReactElement;
}

function hostnameOf(url: string): string | undefined {
  try {
    return new URL(url, window.location.origin).hostname;
  } catch {
    return undefined;
  }
}

/**
 * 本文内絵文字・絵文字リアクションを右クリックすると、絵文字管理権限を持つ
 * ロール（admin/moderator/emoji-editor）にのみリモート絵文字のインポートメニューを
 * 出す（#73、#179）。バックエンド側の `emoji_admin_only` と同じ権限範囲に揃えている。
 * ローカル絵文字や権限のないユーザーには介入せず、渡された要素（`<img>`）をそのまま返す。
 *
 * ローカル/リモートの判定は画像URLのオリジンでは行わない。ローカルのカスタム絵文字も
 * S3/CDN 等の外部ストレージから配信されることがあり、その場合オリジン比較だと常に
 * 「リモート」と誤判定されてしまうため、このサーバーに登録済みの shortcode 一覧
 * （`fetchCustomEmojiShortcodes`）に含まれるかどうかで判定する。
 */
export default function EmojiContextMenu({ shortcode, imageUrl, host, children }: EmojiContextMenuProps) {
  const { t } = useTranslation();
  const { user } = useAuth();
  const [menuPos, setMenuPos] = useState<{ x: number; y: number } | null>(null);
  // インポート画面を開いている間だけ値を持つ。`catalog` が null ならカタログに見つからなかった。
  const [importing, setImporting] = useState<{ catalog: RemoteEmoji | null; error?: string } | null>(null);
  const [knownShortcodes, setKnownShortcodes] = useState<Set<string> | null>(null);
  const menuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    fetchCustomEmojiShortcodes().then(setKnownShortcodes);
  }, []);

  // 未ロード中は安全側（メニューを出さない）に倒す。
  const isRemote = knownShortcodes !== null && !knownShortcodes.has(shortcode);

  useEffect(() => {
    if (!menuPos) return;
    function close(e: MouseEvent) {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) setMenuPos(null);
    }
    function onKey(e: KeyboardEvent) {
      if (e.key === "Escape") setMenuPos(null);
    }
    document.addEventListener("mousedown", close);
    window.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", close);
      window.removeEventListener("keydown", onKey);
    };
  }, [menuPos]);

  if (!getAdminTopics(user?.role).includes("emojis") || !isRemote || !isValidElement(children)) {
    return children;
  }

  function handleContextMenu(e: ReactMouseEvent) {
    e.preventDefault();
    e.stopPropagation();
    setMenuPos({ x: e.clientX, y: e.clientY });
  }

  // 入力欄の初期値にするので、カタログを引き終えてから画面を開く。通信に失敗したら
  // エラーを出して開く（取り込み元が空欄だったのと区別できないと、ライセンスを失わせるため）。
  async function openImportDialog() {
    try {
      setImporting({ catalog: await api.admin.lookupRemoteEmoji({ shortcode, imageUrl, domain: host ?? undefined }) });
    } catch (e) {
      setImporting({ catalog: null, error: getErrorMessage(e) });
    }
  }

  return (
    <>
      {cloneElement(children, { onContextMenu: handleContextMenu } as Record<string, unknown>)}
      {menuPos &&
        createPortal(
          // NoteCard/ReactionChips 内にネストしたままだと祖先の transform 等が
          // 作るスタッキングコンテキストに閉じ込められ、z-index が効かず他のポップオーバーの
          // 裏に隠れてクリックも奪われてしまうため、body 直下へポータルして描画する。
          <div className={styles.popover} style={{ left: menuPos.x, top: menuPos.y }} ref={menuRef}>
            <button
              type="button"
              className={styles.item}
              onClick={(e) => {
                // このメニューはリアクションチップ（`<button>`）の内側にネストされることがあるため、
                // 親要素までクリックが伝播するとリアクションの追加/取消が誤発火し、その結果チップごと
                // アンマウントされてダイアログが開く前に消えてしまう。
                e.stopPropagation();
                setMenuPos(null);
                void openImportDialog();
              }}
            >
              {t("home:emojiContextMenu.importButton")}
            </button>
          </div>,
          document.body,
        )}
      {importing && (
        <EmojiImportDialog
          open
          onClose={() => setImporting(null)}
          shortcode={shortcode}
          imageUrl={imageUrl}
          sourceLabel={importing.catalog?.domain ?? hostnameOf(imageUrl)}
          initialTags={importing.catalog?.tags}
          initialLicense={importing.catalog?.license}
          initialError={importing.error}
          onImported={() => setImporting(null)}
        />
      )}
    </>
  );
}
