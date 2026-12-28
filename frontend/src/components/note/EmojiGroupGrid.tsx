import {
  Fragment,
  type JSX,
  KeyboardEvent,
  ReactNode,
  RefObject,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import { useLazyVisible } from "../../hooks/useLazyVisible";
import styles from "./EmojiPickerPanel.module.css";

// 絵文字ピッカーと管理画面の「ローカル」で共用する、カテゴリ別にたためる絵文字の一覧。

export interface PickerItem {
  key: string;
  /** リアクションとして送信する値（Unicode絵文字文字列 or `:shortcode:`）。 */
  content: string;
  /** 検索対象・alt/title 文字列。 */
  label: string;
  imageUrl?: string;
  /** 画像の実寸・プレースホルダ（`imageUrl`がある場合のみ意味を持つ）。 */
  width?: number;
  height?: number;
  blurhash?: string;
  /** カスタム絵文字のカテゴリ（タブ内でのセクション分け用）。未分類は `null`。 */
  category?: string | null;
}

export interface PickerGroup<T extends PickerItem = PickerItem> {
  /** カスタムとUnicodeで同名のカテゴリがありうるため、種別を前置した識別子。 */
  key: string;
  name: string;
  items: T[];
}

/**
 * カスタム絵文字が数千件規模になりうる一覧・検索結果で一度に描画する button DOM の初期件数、
 * および末尾のセンチネルが可視になるたびに追加する件数。全件を一度に `.map` すると、
 * 特にサーバー到達後はじめて「カスタム」タブを開いた際に描画だけで数秒固まる。
 */
const GRID_PAGE_SIZE = 200;

interface LoadMoreSentinelProps {
  rootRef: RefObject<Element | null>;
  onVisible: () => void;
}

/** `rootRef` のスクロールコンテナ内で可視になるたびに `onVisible` を呼ぶ、高さ1pxの監視用要素。 */
function LoadMoreSentinel({ rootRef, onVisible }: LoadMoreSentinelProps) {
  const ref = useRef<HTMLDivElement>(null);
  const visible = useLazyVisible(ref, rootRef, "300px");
  useEffect(() => {
    if (visible) onVisible();
  }, [visible, onVisible]);
  return <div ref={ref} className={styles.sentinel} aria-hidden="true" />;
}

interface PagedGridProps<T extends PickerItem> {
  items: T[];
  /** 変わったら表示件数を初期値に戻す（検索語・タブなど、一覧そのものが替わる単位）。 */
  resetKey: string;
  rootRef: RefObject<Element | null>;
  renderItem: (item: T) => JSX.Element;
}

/**
 * `items` を `GRID_PAGE_SIZE` 件ずつ段階的に描画するグリッド。`resetKey` が変わると
 * 表示件数を初期値に戻す（`items` の参照では判定しない。1件の編集・移動でも参照が変わり、
 * スクロールして見ていた続きが消えてしまうため）。
 */
export function PagedGrid<T extends PickerItem>({ items, resetKey, rootRef, renderItem }: PagedGridProps<T>) {
  const [visibleCount, setVisibleCount] = useState(GRID_PAGE_SIZE);
  useEffect(() => {
    setVisibleCount(GRID_PAGE_SIZE);
  }, [resetKey]);

  return (
    <div className={styles.grid}>
      {items.slice(0, visibleCount).map(renderItem)}
      {visibleCount < items.length && (
        <LoadMoreSentinel
          rootRef={rootRef}
          onVisible={() => setVisibleCount((c) => Math.min(c + GRID_PAGE_SIZE, items.length))}
        />
      )}
    </div>
  );
}

/**
 * 1行に並びうる件数の上限より多い件数。たたんだセクションはこれだけ描画して1行分の高さで切る
 * （全件を描画したまま隠すと、数千件のカスタム絵文字で描画が固まる）。1カラム36pxなので、
 * ピッカーがこの幅（1,440px）を超えない限り1行目が欠けない。
 */
const COLLAPSED_ITEM_LIMIT = 40;

interface CollapsibleGroupProps<T extends PickerItem> {
  group: PickerGroup<T>;
  resetKey: string;
  rootRef: RefObject<Element | null>;
  renderItem: (item: T) => JSX.Element;
  renderTitle?: (group: PickerGroup<T>) => ReactNode;
}

/**
 * カテゴリ1つ分のセクション。初めは1行分だけ見せ、収まらなければ行末に「全部」ボタンを出す。
 * 押すと全件（`PagedGrid` で段階的に）を出し、ボタンは「たたむ」に変わる。
 */
function CollapsibleGroup<T extends PickerItem>({
  group,
  resetKey,
  rootRef,
  renderItem,
  renderTitle,
}: CollapsibleGroupProps<T>) {
  const { t } = useTranslation();
  const [expanded, setExpanded] = useState(false);
  const [overflow, setOverflow] = useState(group.items.length > COLLAPSED_ITEM_LIMIT);
  const groupRef = useRef<HTMLDivElement>(null);
  const gridRef = useRef<HTMLDivElement>(null);

  // たたんだグリッドは高さ1行で切っているので、中身がそれより高ければ収まっていない。
  // 1行に入る件数はピッカーの幅とセル幅（カスタム絵文字は1〜4カラム）で決まるため実測する。
  useLayoutEffect(() => {
    if (expanded) return;
    const el = gridRef.current;
    if (!el) return;
    const measure = () =>
      setOverflow(group.items.length > COLLAPSED_ITEM_LIMIT || el.scrollHeight > el.clientHeight + 1);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [expanded, group.items]);

  function collapse() {
    setExpanded(false);
    // 長いセクションの下の方でたたむと、見ていた位置ごと中身が消えて後ろのセクションに飛ぶため、
    // たたんだセクションを見える所に戻す。
    requestAnimationFrame(() => groupRef.current?.scrollIntoView({ block: "nearest" }));
  }

  return (
    <div ref={groupRef} className={styles.group}>
      <div className={styles.groupTitle}>{renderTitle ? renderTitle(group) : group.name}</div>
      <div className={styles.groupRow}>
        <div className={styles.groupGrid}>
          {expanded ? (
            <PagedGrid items={group.items} resetKey={resetKey} rootRef={rootRef} renderItem={renderItem} />
          ) : (
            <div ref={gridRef} className={`${styles.grid} ${styles.gridCollapsed}`}>
              {group.items.slice(0, COLLAPSED_ITEM_LIMIT).map(renderItem)}
            </div>
          )}
        </div>
        {(expanded || overflow) && (
          <button
            type="button"
            className={styles.groupToggle}
            aria-expanded={expanded}
            onClick={(e) => {
              e.stopPropagation();
              if (expanded) collapse();
              else setExpanded(true);
            }}
          >
            {expanded ? t("home:reactionPicker.collapse") : t("home:reactionPicker.showAll")}
          </button>
        )}
      </div>
    </div>
  );
}

interface PagedGroupListProps<T extends PickerItem> {
  groups: PickerGroup<T>[];
  /** 変わったら表示件数を初期値に戻す（検索語・タブなど、一覧そのものが替わる単位）。 */
  resetKey: string;
  rootRef: RefObject<Element | null>;
  renderItem: (item: T) => JSX.Element;
  /** セクション名の表示を差し替える（管理画面の改名できる見出し）。 */
  renderTitle?: (group: PickerGroup<T>) => ReactNode;
  /** セクション全体を包む（管理画面のドロップ先）。指定すると空のセクションも描く。 */
  wrapGroup?: (group: PickerGroup<T>, children: ReactNode) => ReactNode;
}

/**
 * `groups` をたためるセクションとして並べる。カテゴリが多いと、たたんだ1行分ずつでも全セクションを
 * 一度に描画すると固まるため、たたんだ状態で描く件数の合計が `GRID_PAGE_SIZE` に達するまでの
 * セクションを描き、末尾のセンチネルが見えるたびに同じ件数分のセクションを足す。
 */
export function PagedGroupList<T extends PickerItem>({
  groups,
  resetKey,
  rootRef,
  renderItem,
  renderTitle,
  wrapGroup,
}: PagedGroupListProps<T>) {
  const showEmpty = !!wrapGroup;
  const shown = useMemo(
    () => (showEmpty ? groups : groups.filter((g) => g.items.length > 0)),
    [groups, showEmpty],
  );
  const [budget, setBudget] = useState(GRID_PAGE_SIZE);
  useEffect(() => {
    setBudget(GRID_PAGE_SIZE);
  }, [resetKey]);

  let shownGroups = 0;
  let spent = 0;
  while (shownGroups < shown.length && spent < budget) {
    spent += Math.min(shown[shownGroups].items.length, COLLAPSED_ITEM_LIMIT);
    shownGroups++;
  }

  return (
    <>
      {shown.slice(0, shownGroups).map((group) => {
        const section = (
          <CollapsibleGroup
            group={group}
            resetKey={resetKey}
            rootRef={rootRef}
            renderItem={renderItem}
            renderTitle={renderTitle}
          />
        );
        return <Fragment key={group.key}>{wrapGroup ? wrapGroup(group, section) : section}</Fragment>;
      })}
      {shownGroups < shown.length && (
        <LoadMoreSentinel rootRef={rootRef} onVisible={() => setBudget((b) => b + GRID_PAGE_SIZE)} />
      )}
    </>
  );
}

/** カテゴリ未設定のセクションの `PickerGroup.key`。 */
export const UNCATEGORIZED_KEY = "c:";

/**
 * カスタム絵文字をカテゴリ別のセクションに分ける。カテゴリ名の昇順で、未設定は末尾の
 * `uncategorizedLabel` セクションにまとめる。
 */
export function groupCustomItems<T extends PickerItem>(
  items: T[],
  uncategorizedLabel: string,
  locale: string,
): PickerGroup<T>[] {
  const byCategory = new Map<string, T[]>();
  const uncategorized: T[] = [];
  for (const item of items) {
    const category = item.category?.trim();
    if (!category) {
      uncategorized.push(item);
      continue;
    }
    const bucket = byCategory.get(category);
    if (bucket) bucket.push(item);
    else byCategory.set(category, [item]);
  }
  const groups: PickerGroup<T>[] = [...byCategory.entries()]
    .sort(([a], [b]) => a.localeCompare(b, locale))
    .map(([name, groupItems]) => ({ key: `c:${name}`, name, items: groupItems }));
  if (uncategorized.length > 0) {
    groups.push({ key: UNCATEGORIZED_KEY, name: uncategorizedLabel, items: uncategorized });
  }
  return groups;
}

/**
 * 絵文字の一覧と検索欄の矢印キー操作。一覧の要素（`bodyRef`）の中の `data-picker-item` を持つ
 * 要素を対象にする。
 */
export function useEmojiGridKeys(
  bodyRef: RefObject<HTMLElement | null>,
  searchRef: RefObject<HTMLInputElement | null>,
) {
  /**
   * いま操作できる絵文字ボタン（文書順）。たたんだセクションで1行目より後ろに隠れている分は
   * 描画されていても見えないので除く。
   */
  function visibleItemButtons(): HTMLElement[] {
    const body = bodyRef.current;
    if (!body) return [];
    return Array.from(body.querySelectorAll<HTMLElement>("[data-picker-item]")).filter((el) => {
      const clip = el.closest(`.${styles.gridCollapsed}`);
      if (!clip) return true;
      return el.getBoundingClientRect().top < clip.getBoundingClientRect().bottom - 1;
    });
  }

  /**
   * 上下矢印の移動先。横長のカスタム絵文字があり1行の件数が行ごとに違うため、添字ではなく画面上の
   * 位置で決める: 真下（真上）の行のうち、横方向の中心がいちばん近いボタン。無ければ `null`。
   */
  function verticalNeighbor(buttons: HTMLElement[], current: HTMLElement, down: boolean): HTMLElement | null {
    const cur = current.getBoundingClientRect();
    const centerX = cur.left + cur.width / 2;
    const rects = buttons.map((el) => ({ el, rect: el.getBoundingClientRect() }));
    const beyond = rects.filter(({ rect }) =>
      down ? rect.top >= cur.bottom - 2 : rect.bottom <= cur.top + 2
    );
    if (beyond.length === 0) return null;
    // 隣の行 = 下なら上端がいちばん上、上なら下端がいちばん下のボタンと同じ行。
    const rowEdge = down
      ? Math.min(...beyond.map(({ rect }) => rect.top))
      : Math.max(...beyond.map(({ rect }) => rect.bottom));
    const row = beyond.filter(({ rect }) =>
      Math.abs((down ? rect.top : rect.bottom) - rowEdge) < cur.height / 2
    );
    let best = row[0];
    for (const candidate of row) {
      const distance = Math.abs(candidate.rect.left + candidate.rect.width / 2 - centerX);
      if (distance < Math.abs(best.rect.left + best.rect.width / 2 - centerX)) best = candidate;
    }
    return best.el;
  }

  /**
   * 絵文字の上の矢印キー（Slack と同じ）。左右は前後の絵文字へ（先頭で左は末尾へ、末尾で右は
   * 先頭へ回る）、上下は上下の行の絵文字へ。いちばん上の行で上を押すと検索欄へ戻る。
   * 一覧のスクロールは、フォーカスした絵文字が見えるようブラウザが合わせる。
   */
  function handleBodyKeyDown(e: KeyboardEvent<HTMLDivElement>) {
    if (!["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown"].includes(e.key)) return;
    const current = (e.target as HTMLElement).closest<HTMLElement>("[data-picker-item]");
    if (!current) return;
    const buttons = visibleItemButtons();
    const index = buttons.indexOf(current);
    if (index < 0) return;
    e.preventDefault();
    if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
      const step = e.key === "ArrowRight" ? 1 : -1;
      buttons[(index + step + buttons.length) % buttons.length].focus();
      return;
    }
    const next = verticalNeighbor(buttons, current, e.key === "ArrowDown");
    if (next) next.focus();
    else if (e.key === "ArrowUp") searchRef.current?.focus();
  }

  /**
   * 検索欄の下矢印、または末尾にカーソルがあるときの右矢印で、先頭の絵文字へ移る。
   * IME の変換中は何もしない（ATOK では下矢印が注目文節の確定など、変換操作に使われる）。
   */
  function handleSearchKeyDown(e: KeyboardEvent<HTMLInputElement>) {
    if (e.key !== "ArrowRight" && e.key !== "ArrowDown") return;
    // 変換中のキーは isComposing、変換確定直後のキーは keyCode 229 で来るブラウザがある。
    if (e.nativeEvent.isComposing || e.keyCode === 229) return;
    if (e.key === "ArrowRight") {
      const input = e.currentTarget;
      const end = input.value.length;
      if (input.selectionStart !== end || input.selectionEnd !== end) return;
    }
    const first = visibleItemButtons()[0];
    if (!first) return;
    e.preventDefault();
    first.focus();
  }

  return { handleBodyKeyDown, handleSearchKeyDown };
}
