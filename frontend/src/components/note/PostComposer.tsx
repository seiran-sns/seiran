import {
  ChangeEvent,
  FormEvent,
  KeyboardEvent,
  Suspense,
  lazy,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import type { TFunction } from "i18next";
import { useTranslation } from "react-i18next";
import {
  ActorSuggestion,
  api,
  BskyEmbedChoice,
  createNoteBody,
  DriveFile,
  Note,
  PollCreateInput,
  PublicEmoji,
  ScheduledPost,
  getErrorMessage,
} from "../../api/client";
import { useStreamingContext } from "../../contexts/StreamingContext";
import { useToast } from "../../contexts/ToastContext";
import {
  defaultScheduleValue,
  draftFromScheduledPost,
  minScheduleValue,
  toDatetimeLocal,
} from "../../lib/scheduledPost";
import {
  acct,
  calcRemaining,
  countGraphemes,
  extractBodyUrls,
} from "../../lib/format";
import { containsKnownCustomEmojiShortcode, fetchCustomEmojis } from "../../lib/customEmojis";
import { useAuth } from "../../contexts/AuthContext";
import { useBskyDeliveryDeferred } from "../../hooks/useMigrationImport";
import { canPostPublic } from "../../lib/roles";
import {
  clearComposerDraft,
  type ComposerDraft,
  DraftPollExpiry,
  DraftTarget,
  loadComposerDraft,
  onComposerDraftRefresh,
  saveComposerDraft,
} from "../../lib/composerDraft";
import { loadComposerDefaults, saveComposerDefaults } from "../../lib/composerDefaults";
import i18n, {
  postLanguages,
  postLanguageBase,
  isPostLanguage,
  type PostLanguage,
} from "../../i18n";
import styles from "./PostComposer.module.css";
import ComposerEditor, { ComposerEditorHandle } from "./ComposerEditor";
import Modal from "../common/Modal";
import { useLowContrast } from "../../stores/lowContrastStore";
import TwemojiEmoji from "../common/TwemojiEmoji";
import UiIcon from "../common/UiIcon";
import blueskyLogo from "../../assets/bluesky-logo.svg";
import fediverseLogo from "../../assets/fediverse-logo.svg";
import DisplayName from "../common/DisplayName";

// 絵文字データセット・ユーザー検索UIは、実際にボタンを押してピッカーを開くまでロードしない
// （バンドルサイズ対策、`ReactionPicker`と同じ方針）。
const EmojiPickerPanel = lazy(() => import("./EmojiPickerPanel"));
const UserIdPickerPanel = lazy(() => import("./UserIdPickerPanel"));

/** ポスト言語選択リスト（`i18n.postLanguages`、表示言語と異なり中国語はバリエーションを
 * 持たない7言語）の表示名キー。値は`AppearanceSettingsPage`の言語ラベルと同じ翻訳キーを
 * 再利用する（言語の自称は表示言語に関わらず常に同じネイティブ表記のため、翻訳文言を
 * 専用に持つ必要がない）。 */
const POST_LANGUAGE_LABEL_KEYS: Record<PostLanguage, string> = {
  ja: "appearanceSettings.languageJa",
  en: "appearanceSettings.languageEn",
  zh: "appearanceSettings.languageZh",
  ko: "appearanceSettings.languageKo",
  es: "appearanceSettings.languageEs",
  de: "appearanceSettings.languageDe",
  fr: "appearanceSettings.languageFr",
};

/** ポスト言語選択の初期値（デフォルトは現在の表示言語）。表示言語が
 * `zh-Hant`/`zh-Hans`のどちらでも、ポスト言語のデフォルトは`zh`に丸める。 */
function defaultPostLanguage(): PostLanguage {
  return postLanguageBase(i18n.language);
}

interface PostComposerProps {
  onPosted?: (note: Note) => void;
  autoFocus?: boolean;
  /** 指定時は返信として投稿する（配信先は元ポストのネットワークに自動ルーティング）。 */
  replyTo?: Note;
  /** 指定時は対象ポストを引用して投稿する。 */
  quoteTo?: Note;
  /** 本文の初期値（ハッシュタグ入力済みでの投稿ダイアログ起動等）。 */
  initialText?: string;
  /** 共有リンクが指定した初期内容（`SharePage`）。指定時は書きかけの下書きを読まず、書き込みも
   * しない（保存済みの書きかけがリンクの内容を隠したり、リンクの内容で消えたりするため）。
   * 公開範囲・配送先もリンクが決めたものなので、送信しても次回の既定値として記憶しない。 */
  sharedContent?: Partial<ComposerDraft>;
  /** 指定時はこの予約投稿を編集する（予約一覧から開く）。予約日時を外して送ると今すぐ投稿する。
   * 返信先・引用元は `replyTo`・`quoteTo` に渡す。書きかけはローカルに保存しない。 */
  editingScheduled?: ScheduledPost;
  /** 予約（新規・編集）を保存したときのコールバック。 */
  onScheduled?: (post: ScheduledPost) => void;
}

type Visibility = "public" | "unlisted" | "followers_only";

/** 添付ファイルの最大件数（バックエンド`validate_attachment_ids`と同じ上限）。 */
const MAX_ATTACHMENTS = 10;

/** アンケート選択肢の件数上限・下限（#228、バックエンド`validate_poll_choices`と同じ）。 */
const MAX_POLL_CHOICES = 10;
const MIN_POLL_CHOICES = 2;

/** アンケートの期限指定（#228）。`DraftPollExpiry`と同じ形。 */
type PollExpiry = DraftPollExpiry;

/** 「経過時間」期限指定のプリセット（秒）。Mastodon等の慣例に合わせる。 */
const POLL_DURATION_PRESETS: { seconds: number; labelKey: string }[] = [
  { seconds: 300, labelKey: "min5" },
  { seconds: 1800, labelKey: "min30" },
  { seconds: 3600, labelKey: "hour1" },
  { seconds: 21600, labelKey: "hour6" },
  { seconds: 86400, labelKey: "day1" },
  { seconds: 259200, labelKey: "day3" },
  { seconds: 604800, labelKey: "day7" },
];

/** CWガイド文の書記素数上限（#229、バックエンド`validate_cw`と同じ）。 */
const MAX_CW_LEN = 100;

/** 公開範囲を狭い順に並べたもの（`direct`は別軸のためここには含めない）。 */
const VISIBILITY_NARROWING_ORDER: Visibility[] = ["public", "unlisted", "followers_only"];

/**
 * 返信先ポストの可視性から、この返信で選択可能な公開範囲（狭める方向のみ）・デフォルト値を
 * 算出する。バックエンド（`ReplyContext::resolve_visibility`）は親より広い範囲への変更も
 * 技術的には許容するが、UIでは「狭めることはできるべき」という要件に合わせて狭める方向の
 * 選択肢のみ提示する。
 */
export function replyVisibilityConstraint(
  replyTo?: Note,
  publicAllowed = true,
): {
  options: Visibility[];
  defaultValue: Visibility;
} {
  const parent = replyTo?.visibility;
  if (parent === "followers_only") {
    return { options: ["followers_only"], defaultValue: "followers_only" };
  }
  if (parent === "unlisted") {
    return { options: ["unlisted", "followers_only"], defaultValue: "unlisted" };
  }
  // パブリック投稿を禁じられたロール（silence / quarantine）は、ひかえめ以下だけを出す。
  if (!publicAllowed) {
    return { options: ["unlisted", "followers_only"], defaultValue: "unlisted" };
  }
  // undefined(public) / "direct" / 想定外値 → 制約なし（3段階すべて選択可）
  return { options: VISIBILITY_NARROWING_ORDER, defaultValue: "public" };
}

/** Bsky embed候補1件（ラジオボタンリストの1アイテム）。 */
interface EmbedCandidate {
  key: string;
  choice: BskyEmbedChoice;
  label: string;
  /** アニメGIF・動画/音声候補のみ。「動画1」等の表記だけではどれか分からないため
   * 小さなサムネイルを添える。動画/音声はサムネイル抽出に失敗している
   * 場合があり、その場合は無し。 */
  thumbnailUrl?: string;
}

function embedChoiceKey(choice: BskyEmbedChoice): string {
  switch (choice.kind) {
    case "poll":
      return "poll";
    case "images":
      return "images";
    case "attachment":
      return `attachment:${choice.id}`;
    case "url":
      return `url:${choice.url}`;
  }
}

/**
 * 添付・本文URL・アンケートから、Bsky embed候補一覧を組み立てる（#227、アンケートは#228で
 * 追加）。アンケートは存在すれば常に先頭・最優先の1アイテム（バックエンドの自動優先順位と
 * 対称）。静止画は非アニメ画像が1件でもあれば全体で1アイテム（Bsky embed.imagesは最大4枚を
 * 1つのembedとして送る）、アニメGIF・動画/音声・本文URLはそれぞれ1件ずつ独立したアイテムになる。
 */
function buildEmbedCandidates(
  attachments: DriveFile[],
  bodyUrls: string[],
  hasPoll: boolean,
  t: TFunction,
): EmbedCandidate[] {
  const images = attachments.filter(
    (a) => !a.isAnimatedImage && a.mimeType.startsWith("image/"),
  );
  const gifs = attachments.filter((a) => a.isAnimatedImage);
  const videos = attachments.filter(
    (a) => a.mimeType.startsWith("video/") || a.mimeType.startsWith("audio/"),
  );

  const candidates: EmbedCandidate[] = [];
  if (hasPoll) {
    candidates.push({
      key: "poll",
      choice: { kind: "poll" },
      label: t("home:postComposer.bskyEmbedChoice.poll"),
    });
  }
  if (images.length > 0) {
    candidates.push({
      key: "images",
      choice: { kind: "images" },
      label: t("home:postComposer.bskyEmbedChoice.images", { count: images.length }),
    });
  }
  gifs.forEach((a, i) => {
    candidates.push({
      key: `attachment:${a.id}`,
      choice: { kind: "attachment", id: a.id },
      label: t("home:postComposer.bskyEmbedChoice.gif", { index: i + 1 }),
      thumbnailUrl: a.thumbnailUrl ?? a.url,
    });
  });
  videos.forEach((a, i) => {
    candidates.push({
      key: `attachment:${a.id}`,
      choice: { kind: "attachment", id: a.id },
      label: t("home:postComposer.bskyEmbedChoice.video", { index: i + 1 }),
      thumbnailUrl: a.thumbnailUrl,
    });
  });
  bodyUrls.forEach((url, i) => {
    candidates.push({
      key: `url:${url}`,
      choice: { kind: "url", url },
      label: t("home:postComposer.bskyEmbedChoice.url", { index: i + 1, url }),
    });
  });
  return candidates;
}

export default function PostComposer({
  onPosted,
  autoFocus,
  replyTo,
  quoteTo,
  initialText,
  sharedContent,
  editingScheduled,
  onScheduled,
}: PostComposerProps) {
  const { t } = useTranslation();
  const { refreshScheduledPostCounts } = useStreamingContext();
  const { showSuccess } = useToast();
  const lowContrast = useLowContrast();
  const { user } = useAuth();
  const bskyDeliveryDeferred = useBskyDeliveryDeferred();
  const publicAllowed = canPostPublic(user?.role);
  const replyConstraint = replyTo ? replyVisibilityConstraint(replyTo, publicAllowed) : null;
  // 返信の配送先トグルは、返信先ポストが実際に持つプロトコル実体のみ表示する（持たない
  // プロトコルへ配送すると親と無関係な独立ポストとして誤配信されるため）。Bsky は
  // followers_only 可視性を配信できないため、親自体が非公開（＝この返信も非公開固定）
  // の場合は通常投稿時のプライベートボタンと同様に選択肢から外す。
  const fediReplyAllowed = !replyTo || replyTo.replyFediAllowed;
  const bskyReplyAllowed =
    !replyTo || (replyTo.replyBskyAllowed && replyTo.visibility !== "followers_only");

  // 投稿ダイアログを閉じても書きかけを失わないよう、ユーザー×対象ポスト単位でローカル
  // ストレージに自動保存する（#193）。マウント時に一度だけ読み込み、以降は入力の都度保存。
  // 依存は`user`全体ではなくidだけにする。`user`は設定の保存（`updateUser`）などで別の
  // オブジェクトに差し替わるが、そのたびに`draftTarget`が変わると下書き保存のeffectが
  // 再実行され、他所（削除して編集再投稿）が書き込んだばかりの下書きを、この
  // コンポーザの古い（空の）内容で消してしまう。
  const userId = user?.id;
  const replyToId = replyTo?.id;
  const quoteToId = quoteTo?.id;
  const editingScheduledId = editingScheduled?.id;
  const isShared = sharedContent !== undefined;
  const draftTarget: DraftTarget | null = useMemo(() => {
    // 予約の編集は予約そのものが下書きなので、ローカルの書きかけ（新規・返信・引用の下書き）に
    // 書き込まない（書き込むと、同じ返信先への別の書きかけを予約の内容で上書きしてしまう）。
    if (userId === undefined || editingScheduledId !== undefined || isShared) return null;
    if (replyToId !== undefined) return { mode: "reply", userId, postId: replyToId };
    if (quoteToId !== undefined) return { mode: "quote", userId, postId: quoteToId };
    return { mode: "compose", userId };
  }, [userId, replyToId, quoteToId, editingScheduledId, isShared]);
  const [initialDraft] = useState<Partial<ComposerDraft> | null>(() =>
    sharedContent
      ? sharedContent
      : editingScheduled
      ? draftFromScheduledPost(editingScheduled)
      : draftTarget
        ? loadComposerDraft(draftTarget)
        : null,
  );
  // 予約投稿（🕒）。オンの間は投稿ボタンが予約日時に投稿する予約になる。予約の編集では最初から
  // オンで、オフにして送ると今すぐ投稿する。
  const [scheduleEnabled, setScheduleEnabled] = useState(!!editingScheduled);
  const [scheduleAt, setScheduleAt] = useState(() =>
    editingScheduled ? toDatetimeLocal(new Date(editingScheduled.scheduledAt)) : "",
  );
  // 新規投稿・引用の「最後に送信した公開範囲・配送先」（返信は親ポストから決まる専用の
  // デフォルトを持つため対象外、後述のdefaultVisibility参照）。
  const [composerDefaults] = useState(() => (replyTo ? null : loadComposerDefaults()));

  const [text, setText] = useState(initialDraft?.text ?? initialText ?? "");
  const [deliverFedi, setDeliverFedi] = useState(
    initialDraft?.deliverFedi ?? composerDefaults?.deliverFedi ?? fediReplyAllowed,
  );
  const [deliverBsky, setDeliverBsky] = useState(
    initialDraft?.deliverBsky ?? composerDefaults?.deliverBsky ?? bskyReplyAllowed,
  );
  // Ctrl+Enter等のショートカット送信・赤枠マーカーが指す「デフォルトの投稿ボタン」。
  // 新規投稿・引用はローカルストレージへ永続化した最後の選択、返信は親ポストから決まる
  // replyConstraint.defaultValueを使う（下のeffectiveDefaultVisibility参照）ため、
  // ここでの初期値はreplyの場合使われない。
  const [defaultVisibility, setDefaultVisibility] = useState<Visibility>(
    composerDefaults?.visibility ?? "public",
  );
  // 下書きが持つ公開範囲（削除して編集再投稿が元の公開範囲を引き継ぐ）。あれば、上の
  // 「最後に送信した値」や返信先から決まる値より優先して、デフォルトの投稿ボタンにする。
  const [draftVisibility, setDraftVisibility] = useState<Visibility | null>(
    initialDraft?.visibility ?? null,
  );
  // Tabキーで投稿ボタンにフォーカスが乗っている間は、そのボタンが赤枠マーカー対象になる
  // （Ctrl+Enterの送信先が打鍵するまで分からないUXを避けるため）。
  const [focusedVisibility, setFocusedVisibility] = useState<Visibility | null>(null);
  const publicBtnRef = useRef<HTMLButtonElement>(null);
  const [posting, setPosting] = useState(false);
  const [error, setError] = useState("");
  const [attachments, setAttachments] = useState<DriveFile[]>(
    initialDraft?.attachments ?? [],
  );
  const [bskyEmbedChoice, setBskyEmbedChoice] = useState<BskyEmbedChoice | null>(
    initialDraft?.bskyEmbedChoice ?? null,
  );
  const [pollEnabled, setPollEnabled] = useState(initialDraft?.pollEnabled ?? false);
  const [pollChoices, setPollChoices] = useState<string[]>(
    initialDraft?.pollChoices ?? ["", ""],
  );
  const [pollMultiple, setPollMultiple] = useState(initialDraft?.pollMultiple ?? false);
  const [pollExpiry, setPollExpiry] = useState<PollExpiry>(
    initialDraft?.pollExpiry ?? { kind: "none" },
  );
  const [cwEnabled, setCwEnabled] = useState(initialDraft?.cwEnabled ?? false);
  const [cwGuide, setCwGuide] = useState(initialDraft?.cwGuide ?? "");
  const [checkedLinkCardUrls, setCheckedLinkCardUrls] = useState<string[]>(
    initialDraft?.linkCardUrls ?? [],
  );
  // ポスト言語（Bsky配送の`langs`にのみ意味を持つ）。デフォルトは現在の表示言語
  // （`composerDefaults`の「最後に送信した値」方式とは異なる）。
  const [language, setLanguage] = useState<PostLanguage>(
    isPostLanguage(initialDraft?.language ?? "")
      ? (initialDraft?.language as PostLanguage)
      : defaultPostLanguage(),
  );
  const [langPickerOpen, setLangPickerOpen] = useState(false);
  const langWrapRef = useRef<HTMLDivElement>(null);
  const langBtnRef = useRef<HTMLButtonElement>(null);
  const [uploading, setUploading] = useState(false);
  const uploadAbortRef = useRef<AbortController | null>(null);
  const uploadCancelledRef = useRef(false);
  const [showPrivateTooltip, setShowPrivateTooltip] = useState(false);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const privateTooltipTimerRef = useRef<number | null>(null);
  const editorRef = useRef<ComposerEditorHandle>(null);
  // 矢印キーナビゲーション（操作ボタン列⇄投稿ボタン列⇄本文）用のボタンref。
  const fediBtnRef = useRef<HTMLButtonElement>(null);
  const bskyBtnRef = useRef<HTMLButtonElement>(null);
  const attachBtnRef = useRef<HTMLButtonElement>(null);
  const pollBtnRef = useRef<HTMLButtonElement>(null);
  const cwBtnRef = useRef<HTMLButtonElement>(null);
  const emojiBtnRef = useRef<HTMLButtonElement>(null);
  const userIdBtnRef = useRef<HTMLButtonElement>(null);
  const scheduleBtnRef = useRef<HTMLButtonElement>(null);
  const unlistedBtnRef = useRef<HTMLButtonElement>(null);
  const privateBtnRef = useRef<HTMLButtonElement>(null);
  const formRef = useRef<HTMLFormElement>(null);
  // 絵文字ショートコード・ユーザーID挿入ピッカー（本文カーソル位置へ挿入）。
  const [emojiPickerOpen, setEmojiPickerOpen] = useState(false);
  const [userIdPickerOpen, setUserIdPickerOpen] = useState(false);
  // Bsky配送ボタンの警告バッジ判定用（Bskyは本文内カスタム絵文字を埋め込めない）。
  // `ComposerEditor`もこの一覧を独自にfetchしているが`fetchCustomEmojis`
  // はプロセス内キャッシュ済みのため二重取得のコストはない。
  const [customEmojis, setCustomEmojis] = useState<PublicEmoji[]>([]);
  useEffect(() => {
    fetchCustomEmojis()
      .then(setCustomEmojis)
      .catch(() => setCustomEmojis([]));
  }, []);
  const hasBskyIncompatibleEmoji =
    deliverBsky && containsKnownCustomEmojiShortcode(text, customEmojis);

  function insertEmojiAtCursor(content: string) {
    setEmojiPickerOpen(false);
    editorRef.current?.insertAtCursor(content);
  }

  function insertUserIdAtCursor(actor: ActorSuggestion) {
    setUserIdPickerOpen(false);
    // `UserIdPickerPanel`は`api.actors.search`を使い、そちらの`target`は
    // （`api.actors.suggest`と異なり）先頭に`@`を含んだ形で返る（`search_actors`
    // ハンドラ参照）ため、ここで重ねて付けると`@@user`になってしまう。
    editorRef.current?.insertAtCursor(actor.target);
  }

  useEffect(() => {
    if (!autoFocus) return;
    // ComposerEditor が装飾DOMの構築後にフォーカスとcaret復元を行う。
  }, [autoFocus]);

  // 本文入力欄（ComposerEditorのcontentEditable要素）の高さ上限を、画面の残り
  // スペースに応じて動的に計算する（固定vh値だと画面が低い時に
  // 投稿ボタンが画面外へ押し出され、逆に画面が高い時は伸び足りず余白が余る）。
  // 「フォーム内の本文欄以外の部分の高さ」を実測し、モーダル内ならダイアログの
  // スクロール可能な祖先の下端、無ければビューポート下端までの残りをそこから
  // 割り当てることで、投稿ボタン等は常に見える位置に留まり、本文欄だけが
  // スクロールに切り替わる。
  useEffect(() => {
    const form = formRef.current;
    const editor = editorRef.current;
    if (!form || !editor) return;

    const MIN_EDITOR_HEIGHT = 72;
    const BOTTOM_MARGIN = 16;

    function findScrollableAncestor(el: HTMLElement): HTMLElement | null {
      let node: HTMLElement | null = el.parentElement;
      while (node && node !== document.body) {
        const style = window.getComputedStyle(node);
        if (
          (style.overflowY === "auto" || style.overflowY === "scroll") &&
          node.scrollHeight > node.clientHeight
        ) {
          return node;
        }
        node = node.parentElement;
      }
      return null;
    }

    function recalc() {
      if (!form || !editor) return;
      const formRect = form.getBoundingClientRect();
      const editorRect = editor.getBoundingClientRect();
      const otherPartsHeight = formRect.height - editorRect.height;
      const scrollableAncestor = findScrollableAncestor(form);
      const containerBottom = scrollableAncestor
        ? Math.min(window.innerHeight, scrollableAncestor.getBoundingClientRect().bottom)
        : window.innerHeight;
      const available = containerBottom - formRect.top - otherPartsHeight - BOTTOM_MARGIN;
      const next = `${Math.max(MIN_EDITOR_HEIGHT, Math.floor(available))}px`;
      if (editor.style.maxHeight !== next) {
        editor.style.maxHeight = next;
      }
    }

    recalc();
    const ro = new ResizeObserver(recalc);
    ro.observe(form);
    window.addEventListener("resize", recalc);
    window.addEventListener("scroll", recalc, true);
    return () => {
      ro.disconnect();
      window.removeEventListener("resize", recalc);
      window.removeEventListener("scroll", recalc, true);
    };
  }, []);

  useEffect(() => {
    if (!draftTarget) return;
    saveComposerDraft(draftTarget, {
      text,
      attachments,
      deliverFedi,
      deliverBsky,
      bskyEmbedChoice,
      pollEnabled,
      pollChoices,
      pollMultiple,
      pollExpiry,
      cwEnabled,
      cwGuide,
      linkCardUrls: checkedLinkCardUrls,
      language,
      ...(draftVisibility ? { visibility: draftVisibility } : {}),
    });
  }, [
    draftTarget,
    draftVisibility,
    text,
    attachments,
    deliverFedi,
    deliverBsky,
    bskyEmbedChoice,
    pollEnabled,
    pollChoices,
    pollMultiple,
    pollExpiry,
    cwEnabled,
    cwGuide,
    checkedLinkCardUrls,
    language,
  ]);

  useEffect(() => {
    if (!draftTarget) return;
    return onComposerDraftRefresh((target) => {
      if (JSON.stringify(target) !== JSON.stringify(draftTarget)) return;
      const draft = loadComposerDraft(draftTarget);
      setText(draft?.text ?? "");
      setAttachments(draft?.attachments ?? []);
      setBskyEmbedChoice(draft?.bskyEmbedChoice ?? null);
      setPollEnabled(draft?.pollEnabled ?? false);
      setPollChoices(draft?.pollChoices ?? ["", ""]);
      setPollMultiple(draft?.pollMultiple ?? false);
      setPollExpiry(draft?.pollExpiry ?? { kind: "none" });
      setCwEnabled(draft?.cwEnabled ?? false);
      setCwGuide(draft?.cwGuide ?? "");
      setCheckedLinkCardUrls(draft?.linkCardUrls ?? []);
      setLanguage(
        isPostLanguage(draft?.language ?? "")
          ? (draft?.language as PostLanguage)
          : defaultPostLanguage(),
      );
      setDeliverFedi(draft?.deliverFedi ?? fediReplyAllowed);
      setDeliverBsky(draft?.deliverBsky ?? bskyReplyAllowed);
      setDraftVisibility(draft?.visibility ?? null);
    });
  }, [draftTarget, fediReplyAllowed, bskyReplyAllowed]);

  useEffect(() => {
    return () => {
      if (privateTooltipTimerRef.current) window.clearTimeout(privateTooltipTimerRef.current);
    };
  }, []);

  useEffect(() => {
    if (!langPickerOpen) return;
    function handleOutsideClick(e: MouseEvent) {
      if (langWrapRef.current && !langWrapRef.current.contains(e.target as Node)) {
        setLangPickerOpen(false);
      }
    }
    document.addEventListener("mousedown", handleOutsideClick);
    return () => document.removeEventListener("mousedown", handleOutsideClick);
  }, [langPickerOpen]);

  function selectLanguage(code: PostLanguage) {
    setLanguage(code);
    setLangPickerOpen(false);
  }

  // Bsky 配送オンの間は🔒️プライベート投稿ボタンをグレーアウトする（Bsky はプロトコル上
  // followers_only を配信できないため相互排他）。吹き出しはホバー・クリックの両方で出す。
  function handlePrivateTooltipEnter() {
    if (!deliverBsky) return;
    setShowPrivateTooltip(true);
  }

  function handlePrivateTooltipLeave() {
    setShowPrivateTooltip(false);
  }

  function handlePrivateTooltipClick() {
    if (!deliverBsky) return;
    setShowPrivateTooltip(true);
    if (privateTooltipTimerRef.current) window.clearTimeout(privateTooltipTimerRef.current);
    privateTooltipTimerRef.current = window.setTimeout(
      () => setShowPrivateTooltip(false),
      3200,
    );
  }

  // 新規投稿・引用の投稿ボタンのうち、公開範囲固有の理由でグレーアウトしているものを判定する
  // （Bsky配送オンとプライベートの相互排他、ひかえめ投稿の引用とパブリックの相互排他）。
  // 文字数超過・送信中等の汎用的な送信ブロック条件はsubmitWithVisibility側で別途弾かれる
  // ため、ここでは含めない。
  function isVisibilityDisabled(v: Visibility): boolean {
    if (v === "followers_only") return deliverBsky;
    if (v === "public") return !publicAllowed || quoteTo?.visibility === "unlisted";
    return false;
  }

  function handleSubmitBtnFocus(v: Visibility) {
    setFocusedVisibility(v);
  }

  function handleSubmitBtnBlur() {
    setFocusedVisibility(null);
  }

  const remaining = calcRemaining(text, deliverBsky);
  const overLimit = remaining < 0;

  const bodyUrls = useMemo(() => extractBodyUrls(text), [text]);
  // 2件以上の非空選択肢が揃って初めて有効なアンケートとして候補化する（未完成のアンケートは
  // どのみち送信ブロックされるため、embed候補としても数えない）。
  const pollNonEmptyChoiceCount = pollChoices.filter((c) => c.trim().length > 0).length;
  const pollChoicesValid = pollEnabled && pollNonEmptyChoiceCount >= MIN_POLL_CHOICES;
  const embedCandidates = useMemo(
    () => buildEmbedCandidates(attachments, bodyUrls, pollChoicesValid, t),
    [attachments, bodyUrls, pollChoicesValid, t],
  );
  // URL選択は本文からそのURLを削除しても選択自体は孤児として有効なまま残す（issue #227
  // 仕様）。他の選択肢へ切り替えれば自然にこのリストから消える。静止画/GIF/動画の選択は、
  // その添付自体が削除されると（下のuseEffectで）選択ごとクリアするため孤児化しない。
  const displayCandidates = useMemo(() => {
    if (
      bskyEmbedChoice?.kind === "url" &&
      !embedCandidates.some((c) => c.key === embedChoiceKey(bskyEmbedChoice))
    ) {
      return [
        ...embedCandidates,
        {
          key: embedChoiceKey(bskyEmbedChoice),
          choice: bskyEmbedChoice,
          label: t("home:postComposer.bskyEmbedChoice.urlOrphan", {
            url: bskyEmbedChoice.url,
          }),
        },
      ];
    }
    return embedCandidates;
  }, [embedCandidates, bskyEmbedChoice, t]);

  // 添付が無く本文URLも無い状態からURLリンクカードを添付する唯一の手段は、一旦本文へURLを
  // 書いてラジオボタンリストからそれを選び、その後本文からURLを削除する（孤児化）という
  // Blueskyの「URL貼り付け→プレビューカード→本文から消してもカードは残る」に近い操作。
  // これを可能にするため、候補が1件でも「URL関連（本文URLがある、または既にURL選択済み）」
  // なら曖昧さの有無に関わらずリストを表示する。
  const hasUrlCandidate = bodyUrls.length > 0 || bskyEmbedChoice?.kind === "url";
  // CW（#229）が有効な間は、Bsky embed選択自体を行わない（隠された本文・添付物を見るには
  // 常にURLリンクカードからseiranの記事詳細ページへ飛ぶ設計のため、選ぶ余地が無い）。
  // そのためラジオボタンリストも表示しない。
  const showEmbedChoiceList =
    deliverBsky && !cwEnabled && (displayCandidates.length >= 2 || hasUrlCandidate);
  // 送信ブロックは「候補が2件以上あるのに未選択」という本当の曖昧さがある場合のみ（候補が
  // URL単独1件だけの場合は選ばなくても送信でき、その場合バックエンドの自動優先順位が
  // そのURLをそのまま採用する）。CW中は候補計算自体を行わないため常にfalse。
  const embedChoiceMissing =
    deliverBsky && !cwEnabled && displayCandidates.length >= 2 && !bskyEmbedChoice;
  // アンケート編集を開いているのに有効な選択肢（2件以上の非空テキスト）が揃っていない間は
  // 送信できない。
  const pollInvalid = pollEnabled && !pollChoicesValid;
  // CWガイド文が空（trim後）、または100書記素を超える間は送信できない。
  const cwInvalid =
    cwEnabled && (cwGuide.trim().length === 0 || countGraphemes(cwGuide) > MAX_CW_LEN);
  // 予約日時が未入力の間は予約できない（過ぎた日時・近すぎる日時はサーバーが理由付きで拒む）。
  const scheduleInvalid = scheduleEnabled && Number.isNaN(new Date(scheduleAt).getTime());
  // 予約中は投稿ボタンに🕒を添え、押すと予約になることを示す。
  const scheduleMark = scheduleEnabled ? (
    <span className={styles.scheduleMark} aria-label={t("home:postComposer.schedule.buttonMark")}>
      <UiIcon emoji="🕒" />
    </span>
  ) : null;

  // Bsky embed選択のラジオボタンリストが出せない場合（Bsky配送オフ or CW中）の代替。
  // seiranは複数のURLリンクカードを同時に持てるため、URL候補はラジオでなくチェックボックス
  // で複数選択できるようにする。本文URL（出現順）の後ろに、チェック済みだが本文から消えた
  // URL（孤児）を追加する点はラジオボタン版の孤児化仕様と同じ。
  const urlCardCandidates = useMemo(() => {
    const list = bodyUrls.map((url, i) => ({
      url,
      label: t("home:postComposer.bskyEmbedChoice.url", { index: i + 1, url }),
    }));
    checkedLinkCardUrls.forEach((url) => {
      if (!list.some((c) => c.url === url)) {
        list.push({
          url,
          label: t("home:postComposer.bskyEmbedChoice.urlOrphan", { url }),
        });
      }
    });
    return list;
  }, [bodyUrls, checkedLinkCardUrls, t]);
  const showUrlCardCheckboxList = (!deliverBsky || cwEnabled) && urlCardCandidates.length > 0;

  function toggleLinkCardUrl(url: string) {
    setCheckedLinkCardUrls((prev) =>
      prev.includes(url) ? prev.filter((u) => u !== url) : [...prev, url],
    );
  }

  // チェックボックスリスト表示中（Bsky配送オフ or CW中）からラジオボタンリストを表示する
  // 状態（Bsky配送オン かつ CWオフ）へ切り替わった瞬間、チェック済みURLのうち最もインデックス
  // の小さいもの（urlCardCandidates内での出現順）をラジオボタンリストの選択へ引き継ぐ。
  // 既に明示選択がある場合は上書きしない。
  useEffect(() => {
    if (!showEmbedChoiceList || bskyEmbedChoice !== null || checkedLinkCardUrls.length === 0) {
      return;
    }
    const candidate = urlCardCandidates.find((c) => checkedLinkCardUrls.includes(c.url));
    if (candidate) setBskyEmbedChoice({ kind: "url", url: candidate.url });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [showEmbedChoiceList]);

  // Bsky配送オフ、または選択済みの静止画/GIF/動画がその添付自体の削除で候補から
  // 消えた場合は選択をクリアする（URL選択のみ孤児として残す、上記参照）。
  useEffect(() => {
    if (!deliverBsky) {
      if (bskyEmbedChoice !== null) setBskyEmbedChoice(null);
      return;
    }
    if (!bskyEmbedChoice || bskyEmbedChoice.kind === "url") return;
    if (!embedCandidates.some((c) => c.key === embedChoiceKey(bskyEmbedChoice))) {
      setBskyEmbedChoice(null);
    }
  }, [deliverBsky, embedCandidates, bskyEmbedChoice]);

  // 返信で表示する公開範囲ボタン。親から狭める方向のみ（replyVisibilityConstraint）、
  // かつ Bsky 配送中は followers_only を除く（プロトコル上フォロワー限定配信ができない
  // ため。新規投稿・引用は常に3段階全て表示し、followers_only はグレーアウト＋ツール
  // チップで理由を説明する既存方式のまま。返信は選択肢が親から動的に絞られるため、
  // 常にグレーアウトされ続けるボタンを出すより非表示にする方が分かりやすい）。
  const replyVisibilityOptions: Visibility[] = (
    replyConstraint?.options ?? []
  ).filter((v) => v !== "followers_only" || !deliverBsky);

  async function submitWithVisibility(v: Visibility) {
    if (
      !text.trim() ||
      overLimit ||
      posting ||
      uploading ||
      embedChoiceMissing ||
      pollInvalid ||
      cwInvalid ||
      scheduleInvalid ||
      user?.did_moved_out
    )
      return;
    setError("");
    setPosting(true);
    try {
      const attachmentIds = attachments.map((a) => a.id);
      const pollPayload: PollCreateInput | undefined = pollChoicesValid
        ? {
            choices: pollChoices.map((c) => c.trim()).filter((c) => c.length > 0),
            multiple: pollMultiple,
            ...(pollExpiry.kind === "at" && pollExpiry.value
              ? { expiresAtIso: new Date(pollExpiry.value).toISOString() }
              : {}),
            ...(pollExpiry.kind === "duration"
              ? { expiresInSeconds: pollExpiry.seconds }
              : {}),
          }
        : undefined;
      const body = createNoteBody(
        text.trim(),
        deliverFedi,
        deliverBsky,
        attachmentIds,
        replyTo?.id,
        undefined,
        v,
        undefined,
        quoteTo?.id,
        bskyEmbedChoice ?? undefined,
        pollPayload,
        cwEnabled ? cwGuide.trim() : undefined,
        showUrlCardCheckboxList ? checkedLinkCardUrls : undefined,
        language,
        attachments.filter((a) => a.isSensitive).map((a) => a.id),
      );
      let note: Note | null = null;
      if (scheduleEnabled) {
        // 予約日時を変えていなければ開いた時点の値をそのまま送る（入力欄は分単位なので、
        // 変えていないのに変えた扱いになって別の画面の変更と衝突しないように）
        const at =
          editingScheduled &&
          scheduleAt === toDatetimeLocal(new Date(editingScheduled.scheduledAt))
            ? editingScheduled.scheduledAt
            : new Date(scheduleAt).toISOString();
        const saved = editingScheduled
          ? await api.scheduledPosts.update(editingScheduled.id, at, body, editingScheduled)
          : await api.scheduledPosts.create(at, body);
        refreshScheduledPostCounts();
        showSuccess(t("home:postComposer.schedule.saved"));
        onScheduled?.(saved);
      } else if (editingScheduled) {
        note = await api.scheduledPosts.publish(editingScheduled.id, body, editingScheduled);
        refreshScheduledPostCounts();
      } else {
        note = await api.notes.create(
          text.trim(),
          deliverFedi,
          deliverBsky,
          attachmentIds,
          replyTo?.id,
          undefined,
          v,
          undefined,
          quoteTo?.id,
          bskyEmbedChoice ?? undefined,
          pollPayload,
          cwEnabled ? cwGuide.trim() : undefined,
          showUrlCardCheckboxList ? checkedLinkCardUrls : undefined,
          language,
          attachments.filter((a) => a.isSensitive).map((a) => a.id),
        );
      }
      setScheduleEnabled(false);
      setScheduleAt("");
      setText("");
      setAttachments([]);
      setBskyEmbedChoice(null);
      setPollEnabled(false);
      setPollChoices(["", ""]);
      setPollMultiple(false);
      setPollExpiry({ kind: "none" });
      setCwEnabled(false);
      setCwGuide("");
      setCheckedLinkCardUrls([]);
      setLanguage(defaultPostLanguage());
      if (draftTarget) clearComposerDraft(draftTarget);
      setDraftVisibility(null);
      // 新規投稿・引用は、実際に送信した公開範囲・配送先を次回以降のデフォルトボタンとして
      // 記憶する（返信は親ポストから決まる専用のデフォルトを持つため対象外）。
      if (!replyTo && !isShared) {
        setDefaultVisibility(v);
        saveComposerDefaults({ visibility: v, deliverFedi, deliverBsky });
      }
      if (note) onPosted?.(note);
    } catch (err) {
      setError(getErrorMessage(err));
    } finally {
      setPosting(false);
    }
  }

  // Tabフォーカス中の投稿ボタンがあればそれを、無ければ「デフォルトの投稿ボタン」（返信は
  // 親ポストから決まるreplyConstraint.defaultValue、新規投稿・引用はローカルストレージへ
  // 永続化したdefaultVisibility）を、キーボードショートカット（Ctrl+Enter等）の送信先および
  // 赤枠マーカーの対象として使う。
  const replyDefaultVisibility =
    draftVisibility && replyConstraint?.options.includes(draftVisibility)
      ? draftVisibility
      : replyConstraint?.defaultValue;
  // パブリック投稿を禁じられたロールでは、記憶した既定値がパブリックでもひかえめを既定にする
  // （パブリックのボタンは押せないので、ショートカット送信が何もしなくなるのを避ける）。
  const composeDefaultVisibility = draftVisibility ?? defaultVisibility;
  const effectiveDefaultVisibility: Visibility = replyTo
    ? focusedVisibility ?? replyDefaultVisibility ?? "public"
    : focusedVisibility ??
      (!publicAllowed && composeDefaultVisibility === "public" ? "unlisted" : composeDefaultVisibility);

  function handlePost(e: FormEvent) {
    e.preventDefault();
    if (!replyTo && isVisibilityDisabled(effectiveDefaultVisibility)) {
      // デフォルトボタンが公開範囲の相互排他でグレーアウトしている間は、無言で意図しない
      // 公開範囲へ送信してしまわないよう、送信の代わりにパブリック投稿へフォーカスを移す。
      publicBtnRef.current?.focus();
      return;
    }
    submitWithVisibility(effectiveDefaultVisibility);
  }

  async function uploadFile(file: File) {
    setError("");
    setUploading(true);
    const controller = new AbortController();
    uploadAbortRef.current = controller;
    try {
      const uploaded = await api.media.upload(file, "post", true, controller.signal);
      setAttachments((prev) => [...prev, uploaded]);
    } catch (err) {
      // 利用者が中止した場合はエラーを出さない。
      if (!controller.signal.aborted) setError(getErrorMessage(err));
    } finally {
      uploadAbortRef.current = null;
      setUploading(false);
    }
  }

  /** アップロード中の通信を打ち切り、順番待ちの残りのファイルも捨てる。 */
  function cancelUpload() {
    uploadCancelledRef.current = true;
    uploadAbortRef.current?.abort();
  }

  async function uploadFiles(files: File[]) {
    uploadCancelledRef.current = false;
    for (const file of files) {
      if (uploadCancelledRef.current) break;
      // 直列アップロード: 都度の残り枠を正しく見るため（並列だと枠超過チェックがずれる）。
      if (attachments.length + 1 > MAX_ATTACHMENTS) break;
      await uploadFile(file);
    }
  }

  function handleFileSelect(e: ChangeEvent<HTMLInputElement>) {
    const files = Array.from(e.target.files ?? []);
    e.target.value = "";
    if (files.length === 0) return;
    uploadFiles(files.slice(0, Math.max(0, MAX_ATTACHMENTS - attachments.length)));
  }

  function removeAttachment(id: string) {
    setAttachments((prev) => prev.filter((a) => a.id !== id));
  }

  function toggleAttachmentSensitive(id: string) {
    setAttachments((prev) =>
      prev.map((a) => (a.id === id ? { ...a, isSensitive: !a.isSensitive } : a)),
    );
  }

  const attachLimitReached = attachments.length >= MAX_ATTACHMENTS;

  // 矢印キーナビゲーション（フォーカスが投稿ボタン上にある間は左右矢印で
  // 3種の投稿ボタンを行き来でき、上矢印でBsky配送ボタンへ。Fedi配送・Bsky配送・添付・
  // アンケート・CWの操作ボタン列にフォーカスがある間は左右矢印でその5個を行き来でき、
  // 上矢印で本文へ、下矢印でデフォルトの投稿ボタン〔無効化中ならパブリック、それも
  // 無効化中なら無反応〕へ）。

  const postButtonsGenericDisabled =
    posting ||
    uploading ||
    !text.trim() ||
    overLimit ||
    embedChoiceMissing ||
    pollInvalid ||
    cwInvalid ||
    scheduleInvalid;

  function isPostButtonDisabled(v: Visibility): boolean {
    if (postButtonsGenericDisabled) return true;
    return !replyTo && isVisibilityDisabled(v);
  }

  function postBtnRefFor(v: Visibility) {
    if (v === "public") return publicBtnRef;
    if (v === "unlisted") return unlistedBtnRef;
    return privateBtnRef;
  }

  const postButtonOrder: Visibility[] = replyTo
    ? replyVisibilityOptions
    : (["public", "unlisted", "followers_only"] as Visibility[]);

  function handlePostBtnKeyDown(e: KeyboardEvent<HTMLButtonElement>, v: Visibility) {
    if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
      e.preventDefault();
      const focusable = postButtonOrder.filter((x) => !isPostButtonDisabled(x));
      const idx = focusable.indexOf(v);
      if (idx === -1) return;
      const delta = e.key === "ArrowLeft" ? -1 : 1;
      const next = focusable[(idx + delta + focusable.length) % focusable.length];
      postBtnRefFor(next).current?.focus();
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      bskyBtnRef.current?.focus();
    }
  }

  const controlBtnKeys = [
    "lang",
    "fedi",
    "bsky",
    "attach",
    "poll",
    "cw",
    "emoji",
    "userId",
    "schedule",
  ] as const;
  type ControlBtnKey = (typeof controlBtnKeys)[number];
  const controlBtnRefs: Record<ControlBtnKey, typeof fediBtnRef> = {
    lang: langBtnRef,
    fedi: fediBtnRef,
    bsky: bskyBtnRef,
    attach: attachBtnRef,
    poll: pollBtnRef,
    cw: cwBtnRef,
    emoji: emojiBtnRef,
    userId: userIdBtnRef,
    schedule: scheduleBtnRef,
  };
  const controlBtnOrder: ControlBtnKey[] = controlBtnKeys.filter((key) => {
    // 言語選択はBsky配送の`langs`にのみ意味を持つため、Bskyボタン自体が出せない
    // （Bsky実体を持たない返信先等）場合は言語選択も出さない。
    if (key === "lang") return bskyReplyAllowed;
    if (key === "fedi") return fediReplyAllowed;
    if (key === "bsky") return bskyReplyAllowed;
    if (key === "attach") return uploading || !attachLimitReached;
    return true;
  });

  function handleControlBtnKeyDown(e: KeyboardEvent<HTMLButtonElement>, key: ControlBtnKey) {
    if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
      e.preventDefault();
      const idx = controlBtnOrder.indexOf(key);
      if (idx === -1) return;
      const delta = e.key === "ArrowLeft" ? -1 : 1;
      const next = controlBtnOrder[(idx + delta + controlBtnOrder.length) % controlBtnOrder.length];
      controlBtnRefs[next].current?.focus();
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      editorRef.current?.focus();
    } else if (e.key === "ArrowDown") {
      e.preventDefault();
      let target = effectiveDefaultVisibility;
      if (isPostButtonDisabled(target)) target = "public";
      if (isPostButtonDisabled(target)) return;
      postBtnRefFor(target).current?.focus();
    }
  }

  return (
    <form
      ref={formRef}
      onSubmit={handlePost}
      className={`${styles.form} ${replyTo ? styles.replyForm : ""}`}
    >
      {replyTo && (
        <div className={styles.replyBanner}>
          <span className={styles.replyTo}>
            {t("home:postComposer.replyToPrefix")}{" "}
            <strong>
              <DisplayName name={replyTo.user.displayName} fallback={replyTo.user.username} emojis={replyTo.emojis} />
            </strong> {acct(replyTo)}
          </span>
          <span className={styles.replySnippet}>{replyTo.text}</span>
        </div>
      )}
      {quoteTo && (
        <div className={styles.replyBanner}>
          <span className={styles.replyTo}>
            {t("home:postComposer.quoteToPrefix")}{" "}
            <strong>
              <DisplayName name={quoteTo.user.displayName} fallback={quoteTo.user.username} emojis={quoteTo.emojis} />
            </strong> {acct(quoteTo)}
          </span>
          <span className={styles.replySnippet}>{quoteTo.text}</span>
        </div>
      )}

      <input
        ref={fileInputRef}
        type="file"
        multiple
        accept="image/*,video/*,audio/*"
        style={{ display: "none" }}
        onChange={handleFileSelect}
      />
      <div className={styles.editorSlot}>
        <ComposerEditor
          ref={editorRef}
          value={text}
          onChange={setText}
          onSubmitShortcut={() =>
            handlePost({ preventDefault() {} } as FormEvent)
          }
          onImagePaste={(file) => {
            if (!uploading && !attachLimitReached) uploadFile(file);
          }}
          placeholder={
            replyTo
              ? t("home:postComposer.replyPlaceholder")
              : quoteTo
                ? t("home:postComposer.quotePlaceholder")
                : t("home:postComposer.placeholder")
          }
          autoFocus={autoFocus}
          federateToBsky={deliverBsky}
        />
      </div>

      <div className={styles.scopeRow}>
        {uploading && <span className={styles.spinner} />}
      </div>

      {replyTo?.visibility === "followers_only" && (
        <div className={styles.visibilityRow}>
          <span className={styles.replyScopeNote}>
            <UiIcon emoji="🔒️" /> {t("home:postComposer.forcedPrivateNote")}
          </span>
        </div>
      )}

      <div className={styles.controlRow}>
        {bskyReplyAllowed && (
          <div className={styles.langBtnWrap} ref={langWrapRef}>
            <button
              ref={langBtnRef}
              type="button"
              className={styles.iconBtn}
              onClick={() => setLangPickerOpen((v) => !v)}
              onKeyDown={(e) => handleControlBtnKeyDown(e, "lang")}
              title={t("home:postComposer.postLanguageHint")}
              aria-label={t("home:postComposer.postLanguageHint")}
              aria-haspopup="listbox"
              aria-expanded={langPickerOpen}
            >
              {language.toUpperCase()}
            </button>
            {langPickerOpen && (
              <div
                className={styles.langPopover}
                role="listbox"
                aria-label={t("home:postComposer.postLanguageHint")}
              >
                {postLanguages.map((code) => (
                  <button
                    key={code}
                    type="button"
                    role="option"
                    aria-selected={code === language}
                    className={`${styles.langOption} ${code === language ? styles.scopeActive : ""}`}
                    onClick={() => selectLanguage(code)}
                  >
                    <span className={styles.langOptionCode}>{code.toUpperCase()}</span>
                    {t(`account:${POST_LANGUAGE_LABEL_KEYS[code]}`)}
                  </button>
                ))}
              </div>
            )}
          </div>
        )}
        {fediReplyAllowed && (
          <button
            ref={fediBtnRef}
            type="button"
            className={`${styles.iconBtn} ${deliverFedi ? styles.scopeActive : ""}`}
            onClick={() => setDeliverFedi((v) => !v)}
            onKeyDown={(e) => handleControlBtnKeyDown(e, "fedi")}
            title={t("home:postComposer.deliverFediHint")}
            aria-label={t("home:postComposer.deliverFediHint")}
          >
            <img className={`${styles.fediverseIcon} ${lowContrast ? styles.calmLogoFedi : ""}`} src={fediverseLogo} alt="" />
          </button>
        )}
        {bskyReplyAllowed && (
          <button
            ref={bskyBtnRef}
            type="button"
            className={`${styles.iconBtn} ${deliverBsky ? styles.scopeActive : ""} ${hasBskyIncompatibleEmoji ? styles.iconBtnEmojiWarn : ""}`}
            onClick={() => setDeliverBsky((v) => !v)}
            onKeyDown={(e) => handleControlBtnKeyDown(e, "bsky")}
            title={[
              t("home:postComposer.deliverBskyHint"),
              ...(hasBskyIncompatibleEmoji ? [t("home:postComposer.bskyEmojiWarningHint")] : []),
              ...(bskyDeliveryDeferred ? [t("home:postComposer.bskyDeliveryDeferredHint")] : []),
            ].join("\n")}
            aria-label={t("home:postComposer.deliverBskyHint")}
          >
            <img className={`${styles.blueskyIcon} ${lowContrast ? styles.calmLogoBsky : ""}`} src={blueskyLogo} alt="" />
            {(hasBskyIncompatibleEmoji || bskyDeliveryDeferred) && (
              <span className={styles.bskyEmojiWarnBadge} aria-hidden="true">
                <TwemojiEmoji emoji="⚠️" className={styles.bskyEmojiWarnBadgeIcon} keepColor />
              </span>
            )}
          </button>
        )}
        <span className={styles.attachBtnWrap}>
        <button
          ref={attachBtnRef}
          type="button"
          className={styles.iconBtn}
          onClick={() => (uploading ? cancelUpload() : fileInputRef.current?.click())}
          onKeyDown={(e) => handleControlBtnKeyDown(e, "attach")}
          disabled={!uploading && attachLimitReached}
          title={uploading ? t("home:postComposer.cancelUploadTitle") : t("home:postComposer.attachTitle")}
          aria-label={uploading ? t("home:postComposer.cancelUploadTitle") : t("home:postComposer.attachTitle")}
        >
          {uploading ? (
            <span className={styles.spinner} />
          ) : (
            <svg className={styles.pictureIcon} viewBox="0 0 24 24" aria-hidden="true">
              <rect x="3.5" y="4.5" width="17" height="15" rx="2" />
              <circle cx="8.5" cy="9.5" r="1.6" />
              <path d="M4.5 18 9 12.8l3 3.2 3.5-4.2L19.5 18Z" />
            </svg>
          )}
        </button>
        {uploading && (
          <span className={styles.uploadCancelHint} role="status">
            {t("home:postComposer.cancelUploadHint")}
          </span>
        )}
        </span>
        <button
          ref={pollBtnRef}
          type="button"
          className={`${styles.iconBtn} ${pollEnabled ? styles.scopeActive : ""}`}
          onClick={() => {
            if (pollEnabled) {
              setPollEnabled(false);
              setPollChoices(["", ""]);
              setPollMultiple(false);
              setPollExpiry({ kind: "none" });
            } else {
              setPollEnabled(true);
            }
          }}
          onKeyDown={(e) => handleControlBtnKeyDown(e, "poll")}
          title={t("home:postComposer.poll.toggleTitle")}
          aria-label={t("home:postComposer.poll.toggleTitle")}
        >
          <UiIcon emoji="📊" />
        </button>
        <button
          ref={cwBtnRef}
          type="button"
          className={`${styles.iconBtn} ${cwEnabled ? styles.scopeActive : ""}`}
          onClick={() => {
            if (cwEnabled) {
              setCwEnabled(false);
              setCwGuide("");
            } else {
              setCwEnabled(true);
            }
          }}
          onKeyDown={(e) => handleControlBtnKeyDown(e, "cw")}
          title={t("home:postComposer.cw.toggleTitle")}
          aria-label={t("home:postComposer.cw.toggleTitle")}
        >
          <UiIcon emoji="⚠️" />
        </button>
        <button
          ref={emojiBtnRef}
          type="button"
          className={styles.iconBtn}
          onClick={() => setEmojiPickerOpen(true)}
          onKeyDown={(e) => handleControlBtnKeyDown(e, "emoji")}
          title={t("home:postComposer.insertEmoji.buttonTitle")}
          aria-label={t("home:postComposer.insertEmoji.buttonTitle")}
        >
          <UiIcon emoji="😀" />
        </button>
        <button
          ref={userIdBtnRef}
          type="button"
          className={styles.iconBtn}
          onClick={() => setUserIdPickerOpen(true)}
          onKeyDown={(e) => handleControlBtnKeyDown(e, "userId")}
          title={t("home:postComposer.insertUserId.buttonTitle")}
          aria-label={t("home:postComposer.insertUserId.buttonTitle")}
        >
          @
        </button>
        <button
          ref={scheduleBtnRef}
          type="button"
          className={`${styles.iconBtn} ${scheduleEnabled ? styles.scopeActive : ""}`}
          onClick={() => {
            if (scheduleEnabled) {
              setScheduleEnabled(false);
            } else {
              setScheduleEnabled(true);
              if (!scheduleAt) setScheduleAt(defaultScheduleValue());
            }
          }}
          onKeyDown={(e) => handleControlBtnKeyDown(e, "schedule")}
          title={t("home:postComposer.schedule.toggleTitle")}
          aria-label={t("home:postComposer.schedule.toggleTitle")}
          aria-pressed={scheduleEnabled}
        >
          <UiIcon emoji="🕒" />
        </button>
        <span
          className={`${styles.charCount} ${overLimit ? styles.charCountOver : ""}`}
        >
          {t("home:postComposer.remainingCount", { count: remaining })}
        </span>
      </div>

      <Modal
        open={emojiPickerOpen}
        onClose={() => setEmojiPickerOpen(false)}
        title={t("home:postComposer.insertEmoji.modalTitle")}
      >
        {emojiPickerOpen && (
          <Suspense fallback={<p>{t("common:loading")}</p>}>
            <EmojiPickerPanel onPick={insertEmojiAtCursor} />
          </Suspense>
        )}
      </Modal>

      <Modal
        open={userIdPickerOpen}
        onClose={() => setUserIdPickerOpen(false)}
        title={t("home:postComposer.insertUserId.modalTitle")}
      >
        {userIdPickerOpen && (
          <Suspense fallback={<p>{t("common:loading")}</p>}>
            <UserIdPickerPanel onPick={insertUserIdAtCursor} />
          </Suspense>
        )}
      </Modal>

      <div className={styles.bottomRow}>
        {scheduleEnabled && (
          <div className={styles.scheduleEditor}>
            <label className={styles.scheduleLabel}>
              <UiIcon emoji="🕒" />
              {t("home:postComposer.schedule.label")}
              <input
                type="datetime-local"
                className={styles.pollExpiryDatetime}
                value={scheduleAt}
                min={minScheduleValue()}
                onChange={(e) => setScheduleAt(e.target.value)}
              />
            </label>
            <span className={styles.scheduleHint}>
              {editingScheduled
                ? t("home:postComposer.schedule.editHint")
                : t("home:postComposer.schedule.hint")}
            </span>
          </div>
        )}
        {cwEnabled && (
          <div className={styles.cwEditor}>
            <input
              type="text"
              className={styles.cwGuideInput}
              value={cwGuide}
              placeholder={t("home:postComposer.cw.guidePlaceholder")}
              onChange={(e) => setCwGuide(e.target.value)}
            />
            <span
              className={`${styles.cwGuideCount} ${
                countGraphemes(cwGuide) > MAX_CW_LEN ? styles.charCountOver : ""
              }`}
            >
              {t("home:postComposer.cw.guideRemainingCount", {
                count: MAX_CW_LEN - countGraphemes(cwGuide),
              })}
            </span>
          </div>
        )}

        {pollEnabled && (
          <div className={styles.pollEditor}>
            {pollChoices.map((choice, index) => (
              <div key={index} className={styles.pollChoiceRow}>
                <input
                  type="text"
                  className={styles.pollChoiceInput}
                  value={choice}
                  maxLength={100}
                  placeholder={t("home:postComposer.poll.choicePlaceholder", {
                    index: index + 1,
                  })}
                  onChange={(e) => {
                    const next = [...pollChoices];
                    next[index] = e.target.value;
                    setPollChoices(next);
                  }}
                />
                {pollChoices.length > MIN_POLL_CHOICES && (
                  <button
                    type="button"
                    className={styles.pollRemoveChoiceBtn}
                    onClick={() =>
                      setPollChoices((prev) => prev.filter((_, i) => i !== index))
                    }
                    title={t("home:postComposer.poll.removeChoice")}
                  >
                    ×
                  </button>
                )}
              </div>
            ))}
            {pollChoices.length < MAX_POLL_CHOICES && (
              <button
                type="button"
                className={styles.pollAddChoiceBtn}
                onClick={() => setPollChoices((prev) => [...prev, ""])}
              >
                + {t("home:postComposer.poll.addChoice")}
              </button>
            )}

            <label className={styles.pollMultipleLabel}>
              <input
                type="checkbox"
                checked={pollMultiple}
                onChange={(e) => setPollMultiple(e.target.checked)}
              />
              {t("home:postComposer.poll.multipleLabel")}
            </label>

            <div className={styles.pollExpiryRow}>
              <label className={styles.pollExpiryOption}>
                <input
                  type="radio"
                  name="pollExpiryKind"
                  checked={pollExpiry.kind === "none"}
                  onChange={() => setPollExpiry({ kind: "none" })}
                />
                {t("home:postComposer.poll.expiryNone")}
              </label>
              <label className={styles.pollExpiryOption}>
                <input
                  type="radio"
                  name="pollExpiryKind"
                  checked={pollExpiry.kind === "at"}
                  onChange={() => setPollExpiry({ kind: "at", value: "" })}
                />
                {t("home:postComposer.poll.expiryAt")}
              </label>
              {pollExpiry.kind === "at" && (
                <input
                  type="datetime-local"
                  className={styles.pollExpiryDatetime}
                  value={pollExpiry.value}
                  onChange={(e) =>
                    setPollExpiry({ kind: "at", value: e.target.value })
                  }
                />
              )}
              <label className={styles.pollExpiryOption}>
                <input
                  type="radio"
                  name="pollExpiryKind"
                  checked={pollExpiry.kind === "duration"}
                  onChange={() =>
                    setPollExpiry({
                      kind: "duration",
                      seconds: POLL_DURATION_PRESETS[0].seconds,
                    })
                  }
                />
                {t("home:postComposer.poll.expiryDuration")}
              </label>
              {pollExpiry.kind === "duration" && (
                <div className={styles.pollDurationPresets}>
                  {POLL_DURATION_PRESETS.map((preset) => (
                    <button
                      key={preset.seconds}
                      type="button"
                      className={`${styles.pollDurationPresetBtn} ${
                        pollExpiry.seconds === preset.seconds ? styles.scopeActive : ""
                      }`}
                      onClick={() =>
                        setPollExpiry({ kind: "duration", seconds: preset.seconds })
                      }
                    >
                      {t(`home:postComposer.poll.duration.${preset.labelKey}`)}
                    </button>
                  ))}
                </div>
              )}
            </div>
          </div>
        )}

        {attachments.length > 0 && (
          <div className={styles.attachGrid}>
            {attachments.map((attached) => (
              <div key={attached.id} className={styles.attachItem}>
                {attached.mimeType.startsWith("video/") ? (
                  <video
                    src={attached.url}
                    controls
                    className={styles.attachThumb}
                  />
                ) : attached.mimeType.startsWith("audio/") ? (
                  <audio
                    src={attached.url}
                    controls
                    className={styles.attachAudio}
                  />
                ) : (
                  <img
                    src={attached.url}
                    alt={t("home:postComposer.attachmentAlt")}
                    className={`${styles.attachThumb} ${attached.isSensitive ? styles.attachThumbSensitive : ""}`}
                  />
                )}
                {attached.mimeType.startsWith("image/") && (
                  <button
                    type="button"
                    className={`${styles.attachNsfwBtn} ${attached.isSensitive ? styles.attachNsfwBtnOn : ""}`}
                    onClick={() => toggleAttachmentSensitive(attached.id)}
                    aria-pressed={!!attached.isSensitive}
                    title={t("home:postComposer.nsfwTooltip")}
                  >
                    <UiIcon emoji="🙈" />
                    NSFW
                  </button>
                )}
                <button
                  type="button"
                  className={styles.attachRemoveBtn}
                  onClick={() => removeAttachment(attached.id)}
                  title={t("home:postComposer.removeAttachmentTitle")}
                >
                  ×
                </button>
              </div>
            ))}
          </div>
        )}

        {showEmbedChoiceList && (
          <div className={styles.embedChoiceList} role="radiogroup" aria-label={t("home:postComposer.bskyEmbedChoice.heading")}>
            <p className={styles.embedChoiceHeading}>
              <img className={styles.embedChoiceBskyIcon} src={blueskyLogo} alt="" />
              {t("home:postComposer.bskyEmbedChoice.heading")}
            </p>
            {displayCandidates.map((candidate) => (
              <label key={candidate.key} className={styles.embedChoiceItem}>
                <input
                  type="radio"
                  name="bskyEmbedChoice"
                  checked={
                    bskyEmbedChoice !== null &&
                    embedChoiceKey(bskyEmbedChoice) === candidate.key
                  }
                  onChange={() => setBskyEmbedChoice(candidate.choice)}
                />
                {candidate.thumbnailUrl && (
                  <img
                    src={candidate.thumbnailUrl}
                    alt=""
                    className={styles.embedChoiceThumb}
                  />
                )}
                {candidate.label}
              </label>
            ))}
          </div>
        )}

        {showUrlCardCheckboxList && (
          <div className={styles.embedChoiceList} role="group" aria-label={t("home:postComposer.linkCardCheckbox.heading")}>
            <p className={styles.embedChoiceHeading}>
              {t("home:postComposer.linkCardCheckbox.heading")}
            </p>
            {urlCardCandidates.map((candidate) => (
              <label key={candidate.url} className={styles.embedChoiceItem}>
                <input
                  type="checkbox"
                  checked={checkedLinkCardUrls.includes(candidate.url)}
                  onChange={() => toggleLinkCardUrl(candidate.url)}
                />
                {candidate.label}
              </label>
            ))}
          </div>
        )}

        {deliverBsky && overLimit && (
          <p className={styles.guide}>
            {replyTo
              ? t("home:postComposer.overLimitReply")
              : t("home:postComposer.overLimitDefault")}
          </p>
        )}

        <div className={styles.footer}>
          {error && <span className={styles.error}>{error}</span>}
          {replyTo ? (
            <div className={styles.postBtnGroup}>
              {replyVisibilityOptions.includes("public") && (
                <button
                  ref={publicBtnRef}
                  type="button"
                  className={`${styles.postBtnVariant} ${effectiveDefaultVisibility === "public" ? styles.postBtnDefault : ""}`}
                  disabled={posting || uploading || !text.trim() || overLimit || embedChoiceMissing || pollInvalid || cwInvalid || scheduleInvalid || user?.did_moved_out}
                  onClick={() => submitWithVisibility("public")}
                  onFocus={() => handleSubmitBtnFocus("public")}
                  onBlur={handleSubmitBtnBlur}
                  onKeyDown={(e) => handlePostBtnKeyDown(e, "public")}
                >
                  <span aria-hidden="true">
                    <UiIcon emoji="🌐" />
                  </span>
                  {t("home:postComposer.postButtonPublic")}
                {scheduleMark}
                </button>
              )}
              {replyVisibilityOptions.includes("unlisted") && (
                <button
                  ref={unlistedBtnRef}
                  type="button"
                  className={`${styles.postBtnVariant} ${effectiveDefaultVisibility === "unlisted" ? styles.postBtnDefault : ""}`}
                  disabled={posting || uploading || !text.trim() || overLimit || embedChoiceMissing || pollInvalid || cwInvalid || scheduleInvalid || user?.did_moved_out}
                  onClick={() => submitWithVisibility("unlisted")}
                  onFocus={() => handleSubmitBtnFocus("unlisted")}
                  onBlur={handleSubmitBtnBlur}
                  onKeyDown={(e) => handlePostBtnKeyDown(e, "unlisted")}
                >
                  <span aria-hidden="true">
                    <UiIcon emoji="🌙" />
                  </span>
                  {t("home:postComposer.postButtonUnlisted")}
                {scheduleMark}
                </button>
              )}
              {replyVisibilityOptions.includes("followers_only") && (
                <button
                  ref={privateBtnRef}
                  type="button"
                  className={`${styles.postBtnVariant} ${effectiveDefaultVisibility === "followers_only" ? styles.postBtnDefault : ""}`}
                  disabled={posting || uploading || !text.trim() || overLimit || embedChoiceMissing || pollInvalid || cwInvalid || scheduleInvalid || user?.did_moved_out}
                  onClick={() => submitWithVisibility("followers_only")}
                  onFocus={() => handleSubmitBtnFocus("followers_only")}
                  onBlur={handleSubmitBtnBlur}
                  onKeyDown={(e) => handlePostBtnKeyDown(e, "followers_only")}
                >
                  <span aria-hidden="true">
                    <UiIcon emoji="🔒️" />
                  </span>
                  {t("home:postComposer.postButtonPrivate")}
                  {scheduleMark}
                </button>
              )}
            </div>
          ) : (
            <div className={styles.postBtnGroup}>
              <button
                ref={publicBtnRef}
                type="button"
                className={`${styles.postBtnVariant} ${effectiveDefaultVisibility === "public" ? styles.postBtnDefault : ""}`}
                disabled={
                  posting ||
                  uploading ||
                  !text.trim() ||
                  overLimit ||
                  embedChoiceMissing ||
                  pollInvalid ||
                  cwInvalid ||
                  scheduleInvalid ||
                  isVisibilityDisabled("public") ||
                  user?.did_moved_out
                }
                title={
                  !publicAllowed
                    ? t("home:postComposer.publicPostRestricted")
                    : quoteTo?.visibility === "unlisted"
                      ? t("home:postComposer.quoteUnlistedPublicConflict")
                      : undefined
                }
                onClick={() => submitWithVisibility("public")}
                onFocus={() => handleSubmitBtnFocus("public")}
                onBlur={handleSubmitBtnBlur}
                onKeyDown={(e) => handlePostBtnKeyDown(e, "public")}
              >
                <span aria-hidden="true">
                  <UiIcon emoji="🌐" />
                </span>
                {t("home:postComposer.postButtonPublic")}
                {scheduleMark}
              </button>
              <button
                ref={unlistedBtnRef}
                type="button"
                className={`${styles.postBtnVariant} ${effectiveDefaultVisibility === "unlisted" ? styles.postBtnDefault : ""}`}
                disabled={posting || uploading || !text.trim() || overLimit || embedChoiceMissing || pollInvalid || cwInvalid || scheduleInvalid || user?.did_moved_out}
                onClick={() => submitWithVisibility("unlisted")}
                onFocus={() => handleSubmitBtnFocus("unlisted")}
                onBlur={handleSubmitBtnBlur}
                onKeyDown={(e) => handlePostBtnKeyDown(e, "unlisted")}
              >
                <span aria-hidden="true">
                  <UiIcon emoji="🌙" />
                </span>
                {t("home:postComposer.postButtonUnlisted")}
                {scheduleMark}
              </button>
              <div
                className={styles.postBtnTooltipWrap}
                onMouseEnter={handlePrivateTooltipEnter}
                onMouseLeave={handlePrivateTooltipLeave}
                onClick={handlePrivateTooltipClick}
              >
                <button
                  ref={privateBtnRef}
                  type="button"
                  className={`${styles.postBtnVariant} ${effectiveDefaultVisibility === "followers_only" ? styles.postBtnDefault : ""}`}
                  disabled={posting || uploading || !text.trim() || overLimit || deliverBsky || scheduleInvalid || user?.did_moved_out}
                  onClick={() => submitWithVisibility("followers_only")}
                  onFocus={() => handleSubmitBtnFocus("followers_only")}
                  onBlur={handleSubmitBtnBlur}
                  onKeyDown={(e) => handlePostBtnKeyDown(e, "followers_only")}
                >
                  <span aria-hidden="true">
                    <UiIcon emoji="🔒️" />
                  </span>
                  {t("home:postComposer.postButtonPrivate")}
                  {scheduleMark}
                </button>
                {showPrivateTooltip && (
                  <span className={styles.popoverBelow} role="status">
                    <img className={styles.popoverBskyIcon} src={blueskyLogo} alt="" />
                    {t("home:postComposer.bskyOffToPrivateHint")}
                  </span>
                )}
              </div>
            </div>
          )}
        </div>
      </div>
    </form>
  );
}
