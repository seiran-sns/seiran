import { Dispatch, DragEvent, ReactNode, SetStateAction, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import { api, CustomEmoji, getErrorMessage } from "../../api/client";
import { useSetAdminRightPane } from "../../contexts/AdminRightPaneContext";
import { useToast } from "../../contexts/ToastContext";
import { useDragEdgeScroll } from "../../hooks/useDragEdgeScroll";
import { emojiAspectSpan } from "../../lib/emojiAspect";
import { isEditConflict } from "../../lib/editDiff";
import { ActionsMenuPopoverList } from "../common/ActionsMenu";
import {
  groupCustomItems,
  PagedGroupList,
  PickerGroup,
  PickerItem,
  UNCATEGORIZED_KEY,
  useEmojiGridKeys,
} from "../note/EmojiGroupGrid";
import EmojiImage from "../note/EmojiImage";
import CategoryTitle from "./CategoryTitle";
import EmojiDetail from "./EmojiDetail";
import EmojiEditDialog from "./EmojiEditDialog";
import panel from "../common/Panel.module.css";
import picker from "../note/EmojiPickerPanel.module.css";
import popover from "../note/EmojiContextMenu.module.css";
import styles from "./LocalEmojisTab.module.css";

interface EmojiItem extends PickerItem {
  emoji: CustomEmoji;
}

interface CategoryDropZoneProps {
  /** 絵文字をドラッグ中（カテゴリ移動モード）か。 */
  dragging: boolean;
  onDrop: () => void;
  children: ReactNode;
}

/**
 * カテゴリ1つ分のドロップ先。ドラッグ中の絵文字が重なっている間、カテゴリ全体を目立たせる。
 * 重なりの状態をここに閉じ込め、カテゴリをまたぐたびに絵文字の一覧を描き直さないようにする。
 */
function CategoryDropZone({ dragging, onDrop, children }: CategoryDropZoneProps) {
  const [over, setOver] = useState(false);
  useEffect(() => {
    if (!dragging) setOver(false);
  }, [dragging]);
  function accept(e: DragEvent) {
    if (!dragging) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "move";
    setOver(true);
  }
  return (
    <div
      className={`${styles.zone} ${dragging ? styles.zoneActive : ""} ${dragging && over ? styles.zoneOver : ""}`}
      onDragEnter={accept}
      onDragOver={accept}
      onDragLeave={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setOver(false);
      }}
      onDrop={(e) => {
        if (!dragging) return;
        e.preventDefault();
        onDrop();
      }}
    >
      {children}
    </div>
  );
}

interface LocalEmojisTabProps {
  emojis: CustomEmoji[];
  setEmojis: Dispatch<SetStateAction<CustomEmoji[]>>;
  /** 一覧をサーバーから取り直す。 */
  reload: () => Promise<void>;
  /** このシートが見えているか。 */
  active: boolean;
}

/**
 * 絵文字管理の「ローカル」。登録済みの絵文字を絵文字ピッカーと同じ体裁で並べ、マウスを載せると
 * 右ペインに内容、クリックで編集、右クリックでメニュー、ドラッグでカテゴリの移動。
 */
export default function LocalEmojisTab({ emojis, setEmojis, reload, active }: LocalEmojisTabProps) {
  const { t, i18n } = useTranslation();
  const { showError } = useToast();
  const setRightPane = useSetAdminRightPane();
  const [keyword, setKeyword] = useState("");
  const [editing, setEditing] = useState<CustomEmoji | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number; emoji: CustomEmoji } | null>(null);
  const [dragging, setDragging] = useState<CustomEmoji | null>(null);
  const bodyRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  // 一覧はページ全体でスクロールするので、画像の遅延表示はビューポートを基準にする。
  const viewportRef = useRef<Element>(null);
  const shownIdRef = useRef<string | null>(null);
  const { handleBodyKeyDown, handleSearchKeyDown } = useEmojiGridKeys(bodyRef, searchRef);

  useDragEdgeScroll(dragging !== null);

  const showDetail = useCallback(
    (emoji: CustomEmoji | undefined) => {
      shownIdRef.current = emoji?.id ?? null;
      setRightPane(
        emoji ? (
          <EmojiDetail emoji={emoji} />
        ) : (
          <div className={panel.placeholder}>{t("admin:emojisPanel.detailHint")}</div>
        ),
      );
    },
    [setRightPane, t],
  );

  // 表示中の絵文字が編集・削除されたら、右ペインの内容も追従させる。
  useEffect(() => {
    if (!active) return;
    showDetail(emojis.find((e) => e.id === shownIdRef.current));
    return () => setRightPane(null);
  }, [active, emojis, showDetail, setRightPane]);

  useEffect(() => {
    if (!menu) return;
    function close(e: MouseEvent) {
      if (!menuRef.current?.contains(e.target as Node)) setMenu(null);
    }
    function onKey(e: KeyboardEvent) {
      if (e.key === "Escape") setMenu(null);
    }
    document.addEventListener("mousedown", close);
    window.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", close);
      window.removeEventListener("keydown", onKey);
    };
  }, [menu]);

  const items: EmojiItem[] = useMemo(
    () =>
      emojis.map((emoji) => ({
        key: emoji.id,
        content: `:${emoji.shortcode}:`,
        label: [emoji.shortcode, ...emoji.tags].join(" "),
        imageUrl: emoji.url ?? undefined,
        width: emoji.width ?? undefined,
        height: emoji.height ?? undefined,
        blurhash: emoji.blurhash ?? undefined,
        category: emoji.category,
        emoji,
      })),
    [emojis],
  );
  const allGroups = useMemo(
    () => groupCustomItems(items, t("home:reactionPicker.uncategorized"), i18n.language),
    [items, t, i18n.language],
  );
  const matchedGroups = useMemo(() => {
    // `\s` は全角スペースも含む。空白区切りの単語すべてに一致するものだけ残す。
    const words = keyword.toLowerCase().split(/\s+/).filter(Boolean);
    if (words.length === 0) return allGroups;
    return allGroups
      .map((group) => ({
        ...group,
        items: group.items.filter(({ emoji }) => {
          const targets = [emoji.shortcode, ...emoji.tags].map((s) => s.toLowerCase());
          return words.every((word) => targets.some((s) => s.includes(word)));
        }),
      }))
      .filter((group) => group.items.length > 0);
  }, [allGroups, keyword]);
  // 「未分類」の絵文字が無くても、ドラッグ中は未設定に戻す移動先として見出しだけ出す。検索中は、
  // 隠れているカテゴリが急に現れないよう、いま見えているカテゴリだけを移動先にする。
  const searching = keyword.trim() !== "";
  const groups = useMemo(() => {
    if (!dragging || searching || matchedGroups.some((group) => group.key === UNCATEGORIZED_KEY)) return matchedGroups;
    const uncategorized: PickerGroup<EmojiItem> = {
      key: UNCATEGORIZED_KEY,
      name: t("home:reactionPicker.uncategorized"),
      items: [],
    };
    return [...matchedGroups, uncategorized];
  }, [dragging, searching, matchedGroups, t]);

  function reportFailure(error: unknown) {
    showError(getErrorMessage(error));
    // 手元の一覧が古いままだと、やり直しても同じ衝突になる。
    if (isEditConflict(error)) void reload();
  }

  function applySaved(saved: CustomEmoji) {
    const { category, tags, license } = saved;
    setEmojis((prev) => prev.map((e) => (e.id === saved.id ? { ...e, category, tags, license } : e)));
  }

  async function moveTo(emoji: CustomEmoji, category: string) {
    const from = emoji.category ?? "";
    if (from.trim() === category) return;
    const setCategory = (value: string | null) =>
      setEmojis((prev) => prev.map((e) => (e.id === emoji.id ? { ...e, category: value } : e)));
    setCategory(category || null);
    try {
      applySaved(await api.admin.updateEmoji(emoji.id, { category: { from, to: category } }));
    } catch (e) {
      setCategory(emoji.category);
      reportFailure(e);
    }
  }

  async function renameCategory(from: string, to: string, emojiIds: string[]): Promise<boolean> {
    const merge = allGroups.some((group) => group.key !== UNCATEGORIZED_KEY && group.name === to);
    if (merge && !confirm(t("admin:emojisPanel.mergeCategoryConfirm", { from, to }))) return false;
    try {
      await api.admin.renameEmojiCategory({ from, to, emoji_ids: emojiIds, merge });
      await reload();
      return true;
    } catch (e) {
      reportFailure(e);
      return false;
    }
  }

  async function remove(emoji: CustomEmoji) {
    if (!confirm(t("admin:emojisPanel.deleteConfirm", { shortcode: emoji.shortcode }))) return;
    try {
      await api.admin.deleteEmoji(emoji.id);
      setEmojis((prev) => prev.filter((e) => e.id !== emoji.id));
      setEditing(null);
    } catch (e) {
      reportFailure(e);
    }
  }

  function renderItem(item: EmojiItem) {
    const { emoji } = item;
    const span = emojiAspectSpan(item.width, item.height);
    // `<button>` は Firefox でドラッグできないため、`div` をボタンとして扱う。
    return (
      <div
        key={item.key}
        role="button"
        tabIndex={0}
        className={`${picker.item} ${picker[`span${span}`]} ${styles.item} ${
          dragging?.id === emoji.id ? styles.itemDragging : ""
        }`}
        data-picker-item=""
        aria-label={item.content}
        draggable
        onMouseEnter={() => showDetail(emoji)}
        onFocus={() => showDetail(emoji)}
        onClick={() => setEditing(emoji)}
        onKeyDown={(e) => {
          if (e.key !== "Enter" && e.key !== " ") return;
          e.preventDefault();
          setEditing(emoji);
        }}
        onContextMenu={(e) => {
          e.preventDefault();
          setMenu({ x: e.clientX, y: e.clientY, emoji });
        }}
        onDragStart={(e) => {
          e.dataTransfer.effectAllowed = "move";
          e.dataTransfer.setData("text/plain", item.content);
          setMenu(null);
          // dragstart の最中に DOM を変えると、Chrome がドラッグを取り消すことがある。
          setTimeout(() => setDragging(emoji));
        }}
        onDragEnd={() => setTimeout(() => setDragging(null))}
      >
        {item.imageUrl ? (
          <EmojiImage src={item.imageUrl} alt="" blurhash={item.blurhash} span={span} rootRef={viewportRef} />
        ) : (
          "?"
        )}
      </div>
    );
  }

  return (
    <>
      <input
        ref={searchRef}
        type="text"
        className={`${picker.search} ${styles.search}`}
        value={keyword}
        onChange={(e) => setKeyword(e.target.value)}
        onKeyDown={handleSearchKeyDown}
        placeholder={t("admin:emojisPanel.searchPlaceholder")}
      />
      <div ref={bodyRef} className={styles.list} onKeyDown={handleBodyKeyDown}>
        {matchedGroups.length === 0 && !dragging ? (
          <p className={panel.message}>{t("admin:emojisPanel.emptyMessage")}</p>
        ) : (
          <PagedGroupList
            groups={groups}
            resetKey={keyword}
            rootRef={viewportRef}
            renderItem={renderItem}
            renderTitle={(group) =>
              group.key === UNCATEGORIZED_KEY ? (
                group.name
              ) : (
                <CategoryTitle
                  name={group.name}
                  // 検索で絞り込んでいても、カテゴリの絵文字すべてを対象にする。
                  onStart={() => allGroups.find((g) => g.key === group.key)?.items.map((i) => i.emoji.id) ?? []}
                  onRename={renameCategory}
                />
              )
            }
            wrapGroup={(group, children) => (
              <CategoryDropZone
                dragging={dragging !== null}
                onDrop={() => {
                  // 移動した絵文字の要素は作り直され、`dragend` が届かないので、ここで終える。
                  setDragging(null);
                  if (dragging) void moveTo(dragging, group.key === UNCATEGORIZED_KEY ? "" : group.name);
                }}
              >
                {children}
              </CategoryDropZone>
            )}
          />
        )}
      </div>

      {menu &&
        createPortal(
          <div ref={menuRef} className={popover.popover} style={{ left: menu.x, top: menu.y }}>
            <ActionsMenuPopoverList
              items={[
                { key: "edit", label: t("admin:emojisPanel.editButton"), onClick: () => setEditing(menu.emoji) },
                { key: "delete", label: t("common:delete"), danger: true, onClick: () => void remove(menu.emoji) },
              ]}
              onPick={(item) => {
                setMenu(null);
                item.onClick();
              }}
            />
          </div>,
          document.body,
        )}

      {editing && (
        <EmojiEditDialog
          key={editing.id}
          emoji={editing}
          emojis={emojis}
          onClose={() => setEditing(null)}
          onSaved={(saved) => {
            applySaved(saved);
            setEditing(null);
          }}
          onDelete={(emoji) => void remove(emoji)}
        />
      )}
    </>
  );
}
