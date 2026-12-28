import { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { api, FrequentReaction, PublicEmoji } from "../../api/client";
import { postLanguageBase } from "../../i18n";
import {
  fetchCustomEmojis,
  isLocalCustomEmoji,
  parseCustomEmojiShortcode,
  parseReactionContent,
} from "../../lib/customEmojis";
import { EmojiAnnotationIndex, loadEmojiAnnotationIndex } from "../../lib/emojiAnnotations";
import { unicodeEmojiGroups } from "../../lib/emojiData";
import { currentUtcOffsetMinutes } from "../../lib/reactionTimeSlot";
import { emojiAspectSpan } from "../../lib/emojiAspect";
import TwemojiEmoji from "../common/TwemojiEmoji";
import { groupCustomItems, PagedGrid, PagedGroupList, PickerGroup, PickerItem, useEmojiGridKeys } from "./EmojiGroupGrid";
import EmojiImage from "./EmojiImage";
import styles from "./EmojiPickerPanel.module.css";

type Tab = "frequent" | "unicode" | "custom";

interface EmojiPickerPanelProps {
  onPick: (content: string) => void;
  /** Bsky宛DMリアクション等、Unicode絵文字のみ選択可能にしたい場合に指定する。
   * カスタム絵文字タブを隠し、よく使う絵文字タブからもカスタム絵文字を除外する。 */
  unicodeOnly?: boolean;
}

const SEARCH_RESULT_LIMIT = 100;

/** 検索結果がこの件数以上なら、タブと同じカテゴリ別のたためるセクションに分けて出す。 */
const SEARCH_GROUPING_THRESHOLD = 30;

const unicodeGroups: PickerGroup[] = unicodeEmojiGroups.map((group) => ({
  key: `u:${group.name}`,
  name: group.name,
  items: group.emojis.map((e) => ({ key: `u:${e.emoji}`, content: e.emoji, label: e.name })),
}));

/** カスタム絵文字＋Unicode絵文字を検索・タブ切り替えで選べるピッカー本体（Modal 内に描画する）。 */
export default function EmojiPickerPanel({ onPick, unicodeOnly = false }: EmojiPickerPanelProps) {
  const { t, i18n } = useTranslation();
  const [customEmojis, setCustomEmojis] = useState<PublicEmoji[]>([]);
  const [frequent, setFrequent] = useState<FrequentReaction[]>([]);
  const [loading, setLoading] = useState(true);
  const [query, setQuery] = useState("");
  const [tab, setTab] = useState<Tab>("unicode");
  const [annotations, setAnnotations] = useState<EmojiAnnotationIndex>(new Map());
  const bodyRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    // `i18n.language` は検出された生の言語コード（例: "ja-JP"）を返すことがあるため、
    // `displayLanguages` と同じ表記に解決済みの `resolvedLanguage` を優先する。絵文字
    // アノテーションデータは表示言語と異なり中国語のバリエーションを持たないため、
    // `postLanguageBase` で `zh-Hant`/`zh-Hans` を `zh` に丸める。
    const detected = i18n.resolvedLanguage ?? i18n.language;
    const uiLanguage = postLanguageBase(detected);
    let cancelled = false;
    loadEmojiAnnotationIndex(uiLanguage).then((index) => {
      if (!cancelled) setAnnotations(index);
    });
    return () => {
      cancelled = true;
    };
  }, [i18n.language, i18n.resolvedLanguage]);

  useEffect(() => {
    if (unicodeOnly && tab === "custom") setTab("unicode");
  }, [unicodeOnly, tab]);

  useEffect(() => {
    let cancelled = false;
    Promise.all([
      fetchCustomEmojis().catch(() => [] as PublicEmoji[]),
      api.reactions
        .frequent(currentUtcOffsetMinutes())
        .catch(() => ({ items: [] as FrequentReaction[] })),
    ]).then(([emojis, frequentRes]) => {
      if (cancelled) return;
      setCustomEmojis(emojis);
      setFrequent(frequentRes.items);
      if (frequentRes.items.length > 0) setTab("frequent");
      setLoading(false);
    });
    return () => {
      cancelled = true;
    };
  }, []);

  const customItems: PickerItem[] = useMemo(
    () =>
      customEmojis.map((e) => ({
        key: `custom:${e.name}`,
        content: `:${e.name}:`,
        label: [e.name, ...e.aliases].join(" "),
        imageUrl: e.url,
        width: e.width,
        height: e.height,
        blurhash: e.blurhash,
        category: e.category,
      })),
    [customEmojis]
  );

  const customGroups: PickerGroup[] = useMemo(
    () => groupCustomItems(customItems, t("home:reactionPicker.uncategorized"), i18n.language),
    [customItems, i18n.language, t]
  );

  const frequentItems: PickerItem[] = useMemo(() => {
    // `f.content` はDBの生content（`:shortcode@.:` 等ホスト付きになりうる）なので、shortcode
    // 部分だけを取り出してローカルカスタム絵文字一覧（host無し `:shortcode:` キー）と照合する。
    const customByShortcode = new Map(
      customItems.map((i) => [parseCustomEmojiShortcode(i.content), i])
    );
    return frequent
      .filter((f) => !unicodeOnly || parseReactionContent(f.content) === null)
      .map((f) => {
        const parsed = parseReactionContent(f.content);
        const custom =
          parsed && isLocalCustomEmoji(parsed) ? customByShortcode.get(parsed.shortcode) : undefined;
        if (custom) return custom;
        return { key: `frequent:${f.content}`, content: f.content, label: f.content, imageUrl: f.emojiUrl ?? undefined };
      });
  }, [frequent, customItems, unicodeOnly]);

  const searchResults: { items: PickerItem[]; groups: PickerGroup[] | null } | null = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return null;
    const customMatches = unicodeOnly ? [] : customItems.filter((i) => i.label.toLowerCase().includes(q));
    // Unicode 側は件数を絞りつつ、どのグループの一致かを保ったまま集める。
    let unicodeBudget = SEARCH_RESULT_LIMIT;
    const unicodeMatchGroups: PickerGroup[] = [];
    for (const group of unicodeGroups) {
      if (unicodeBudget <= 0) break;
      const matched = group.items
        .filter((item) => {
          if (item.content.includes(q)) return true;
          if (item.label.toLowerCase().includes(q)) return true;
          const words = annotations.get(item.content);
          return words?.some((w) => w.toLowerCase().includes(q)) ?? false;
        })
        .slice(0, unicodeBudget);
      unicodeBudget -= matched.length;
      if (matched.length > 0) unicodeMatchGroups.push({ ...group, items: matched });
    }
    const items = [...customMatches, ...unicodeMatchGroups.flatMap((g) => g.items)];
    const groups =
      items.length >= SEARCH_GROUPING_THRESHOLD
        ? [
            ...groupCustomItems(customMatches, t("home:reactionPicker.uncategorized"), i18n.language),
            ...unicodeMatchGroups,
          ]
        : null;
    return { items, groups };
  }, [query, customItems, annotations, unicodeOnly, t, i18n.language]);

  function renderItem(item: PickerItem) {
    const span = item.imageUrl ? emojiAspectSpan(item.width, item.height) : 1;
    return (
      <button
        key={item.key}
        type="button"
        className={`${styles.item} ${styles[`span${span}`]}`}
        data-picker-item=""
        title={item.label}
        onClick={(e) => {
          e.stopPropagation();
          onPick(item.content);
        }}
      >
        {item.imageUrl ? (
          <EmojiImage src={item.imageUrl} alt={item.label} blurhash={item.blurhash} span={span} rootRef={bodyRef} />
        ) : (
          <TwemojiEmoji emoji={item.content} className={styles.itemImg} />
        )}
      </button>
    );
  }

  const { handleBodyKeyDown, handleSearchKeyDown } = useEmojiGridKeys(bodyRef, searchRef);
  // 検索語・タブが変わったら一覧の表示件数を初期値に戻す。
  const resetKey = `${tab}|${query}`;

  return (
    <div className={styles.wrap}>
      <input
        ref={searchRef}
        type="text"
        className={styles.search}
        placeholder={t("home:reactionPicker.searchPlaceholder")}
        value={query}
        onChange={(e) => setQuery(e.target.value)}
        onKeyDown={handleSearchKeyDown}
        autoFocus
      />

      {!query.trim() && (
        <div className={styles.tabs}>
          <button
            type="button"
            className={`${styles.tab} ${tab === "frequent" ? styles.tabActive : ""}`}
            onClick={() => setTab("frequent")}
          >
            {t("home:reactionPicker.tabFrequent")}
          </button>
          <button
            type="button"
            className={`${styles.tab} ${tab === "unicode" ? styles.tabActive : ""}`}
            onClick={() => setTab("unicode")}
          >
            {t("home:reactionPicker.tabUnicode")}
          </button>
          {!unicodeOnly && (
            <button
              type="button"
              className={`${styles.tab} ${tab === "custom" ? styles.tabActive : ""}`}
              onClick={() => setTab("custom")}
            >
              {t("home:reactionPicker.tabCustom")}
            </button>
          )}
        </div>
      )}

      <div className={styles.body} ref={bodyRef} onKeyDown={handleBodyKeyDown}>
        {loading ? (
          <p className={styles.message}>{t("common:loading")}</p>
        ) : query.trim() ? (
          searchResults && searchResults.groups ? (
            <PagedGroupList groups={searchResults.groups} resetKey={resetKey} rootRef={bodyRef} renderItem={renderItem} />
          ) : searchResults && searchResults.items.length > 0 ? (
            <PagedGrid items={searchResults.items} resetKey={resetKey} rootRef={bodyRef} renderItem={renderItem} />
          ) : (
            <p className={styles.message}>{t("home:reactionPicker.noResults")}</p>
          )
        ) : tab === "frequent" ? (
          frequentItems.length > 0 ? (
            <div className={styles.grid}>{frequentItems.map(renderItem)}</div>
          ) : (
            <p className={styles.message}>{t("home:reactionPicker.noFrequent")}</p>
          )
        ) : tab === "custom" ? (
          customItems.length > 0 ? (
            <PagedGroupList groups={customGroups} resetKey={resetKey} rootRef={bodyRef} renderItem={renderItem} />
          ) : (
            <p className={styles.message}>{t("home:reactionPicker.noCustomEmojis")}</p>
          )
        ) : (
          <PagedGroupList groups={unicodeGroups} resetKey={resetKey} rootRef={bodyRef} renderItem={renderItem} />
        )}
      </div>
    </div>
  );
}
