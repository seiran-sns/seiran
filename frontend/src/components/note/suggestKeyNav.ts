import type { KeyboardEvent } from "react";

/** サジェスト一覧の項目ボタンに付ける属性。 */
export const SUGGEST_ITEM_ATTR = "data-suggest-item";
/** 入力欄とサジェスト一覧を内包する要素に付ける属性（矢印キーで行き来する範囲）。 */
export const SUGGEST_ROOT_ATTR = "data-suggest-root";

function items(root: Element): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(`[${SUGGEST_ITEM_ATTR}]`));
}

/**
 * 入力欄の下矢印で、サジェスト一覧の先頭の項目へ移る（絵文字ピッカーと同じ操作）。
 * IME の変換中は何もしない（変換操作に矢印キーが使われるため）。
 */
export function suggestInputKeyDown(e: KeyboardEvent<HTMLInputElement>) {
  if (e.key !== "ArrowDown") return;
  // 変換中のキーは isComposing、変換確定直後のキーは keyCode 229 で来るブラウザがある。
  if (e.nativeEvent.isComposing || e.keyCode === 229) return;
  const root = e.currentTarget.closest(`[${SUGGEST_ROOT_ATTR}]`);
  const first = root && items(root)[0];
  if (!first) return;
  e.preventDefault();
  first.focus();
}

/** サジェスト一覧内の上下矢印（Tab / Shift+Tab と同じ順）。先頭で上を押すと入力欄へ戻る。 */
export function suggestListKeyDown(e: KeyboardEvent<HTMLElement>) {
  if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
  const target = e.target as HTMLElement;
  const root = target.closest(`[${SUGGEST_ROOT_ATTR}]`);
  if (!root || !target.hasAttribute(SUGGEST_ITEM_ATTR)) return;
  const list = items(root);
  const index = list.indexOf(target);
  if (index < 0) return;
  e.preventDefault();
  if (e.key === "ArrowDown") {
    list[Math.min(index + 1, list.length - 1)].focus();
  } else if (index > 0) {
    list[index - 1].focus();
  } else {
    root.querySelector<HTMLInputElement>("input[type=text], input:not([type])")?.focus();
  }
}
