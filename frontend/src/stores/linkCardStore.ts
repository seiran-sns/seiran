import { useCallback, useSyncExternalStore } from "react";
import type { LinkCard } from "../api/types";

/**
 * WS `linkCardAdded` で後から届いたリンクカード（ノートIDキー）。
 * Fedi受信投稿のカードは投稿の配信より遅れて出来上がるため、タイムラインに出た時点の
 * `note.linkCards` には無い。NoteCard は `note.linkCards` にここの分を足して描画する。
 */
const added = new Map<string, LinkCard[]>();
const listeners = new Map<string, Set<() => void>>();
const EMPTY: LinkCard[] = [];

export function addLinkCard(noteId: string, card: LinkCard): void {
  const existing = added.get(noteId) ?? EMPTY;
  const index = existing.findIndex((c) => c.url === card.url);
  const next = index < 0 ? [...existing, card] : existing.map((c, i) => (i === index ? card : c));
  added.set(noteId, next);
  listeners.get(noteId)?.forEach((listener) => listener());
}

/** 編集で本文が変わったノートの、編集前の本文について届いたカードを捨てる。 */
export function clearLinkCards(noteId: string): void {
  if (!added.delete(noteId)) return;
  listeners.get(noteId)?.forEach((listener) => listener());
}

function subscribe(noteId: string, listener: () => void): () => void {
  let set = listeners.get(noteId);
  if (!set) {
    set = new Set();
    listeners.set(noteId, set);
  }
  set.add(listener);
  return () => {
    set!.delete(listener);
    if (set!.size === 0) listeners.delete(noteId);
  };
}

export function getAddedLinkCards(noteId: string): LinkCard[] {
  return added.get(noteId) ?? EMPTY;
}

/** `cards` に `extra`（WS で後から届いた分）を足して返す。URL で重複排除し、同じ URL は
 * `cards` 側を優先する。足すものが無ければ `cards` をそのまま返す。 */
export function mergeLinkCards(cards: LinkCard[], extra: LinkCard[]): LinkCard[] {
  if (extra.length === 0) return cards;
  const known = new Set(cards.map((c) => c.url));
  const fresh = extra.filter((c) => !known.has(c.url));
  return fresh.length === 0 ? cards : [...cards, ...fresh];
}

export function useLinkCards(noteId: string, cards: LinkCard[]): LinkCard[] {
  const sub = useCallback((listener: () => void) => subscribe(noteId, listener), [noteId]);
  const getSnapshot = useCallback(() => getAddedLinkCards(noteId), [noteId]);
  return mergeLinkCards(cards, useSyncExternalStore(sub, getSnapshot, getSnapshot));
}
