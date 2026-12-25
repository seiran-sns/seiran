import { useCallback, useEffect, useSyncExternalStore } from "react";
import { api, Note } from "../api/client";
import { clearLinkCards } from "./linkCardStore";
import { setPollState } from "./pollVoteStore";

/**
 * WS `noteEdited` で編集が知らされたノートの、編集後の内容（ノートIDキー）。
 * 知らせには本文が載っていないので、そのノートを表示しているコンポーネントがあるとき（または
 * 次に表示されたとき）に取り直す。
 */
const edited = new Map<string, Note>();
/** 編集の知らせを受けたが、まだ取り直していないノート。 */
const stale = new Set<string>();
const listeners = new Map<string, Set<() => void>>();

async function refresh(noteId: string): Promise<void> {
  if (!stale.delete(noteId)) return;
  try {
    const note = await api.notes.get(noteId);
    // 選択肢が変わると投票はサーバー側で取り消されているので、閲覧者の投票状態ごと置き換える。
    if (note.poll) setPollState(noteId, { poll: note.poll, votedByMe: note.poll.votedByMe ?? [] });
    edited.set(noteId, note);
    listeners.get(noteId)?.forEach((listener) => listener());
  } catch {
    // 取り直せなければ編集前の内容のまま表示する（次に読み込んだときに新しくなる）。
  }
}

/** WS `noteEdited` の受信。 */
export function markNoteEdited(noteId: string): void {
  clearLinkCards(noteId);
  stale.add(noteId);
  if (listeners.has(noteId)) void refresh(noteId);
}

/** 自分で編集した結果を、WS の知らせを待たずに表示中のノートへ反映する。 */
export function applyNoteEdit(note: Note): void {
  stale.delete(note.id);
  edited.set(note.id, note);
  listeners.get(note.id)?.forEach((listener) => listener());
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

const time = (iso?: string) => (iso ? new Date(iso).getTime() : 0);

/** `note` より新しい編集後の内容があれば、編集で変わる項目だけを差し替えて返す。 */
export function mergeEdit(note: Note, edit: Note | undefined): Note {
  if (!edit || time(edit.editedAt) <= time(note.editedAt)) return note;
  return {
    ...note,
    text: edit.text,
    contentHtml: edit.contentHtml,
    contentWarning: edit.contentWarning,
    contentWarningHtml: edit.contentWarningHtml,
    emojis: edit.emojis,
    attachments: edit.attachments,
    linkCards: edit.linkCards,
    poll: edit.poll,
    quoteId: edit.quoteId,
    quoteStatus: edit.quoteStatus,
    quote: edit.quote,
    editedAt: edit.editedAt,
  };
}

/** 表示するノートに、WS で知らされた編集を反映する。 */
export function useEditedNote(note: Note): Note {
  const id = note.id;
  const sub = useCallback((listener: () => void) => subscribe(id, listener), [id]);
  const getSnapshot = useCallback(() => edited.get(id), [id]);
  const edit = useSyncExternalStore(sub, getSnapshot, getSnapshot);
  useEffect(() => {
    void refresh(id);
  }, [id]);
  return mergeEdit(note, edit);
}
