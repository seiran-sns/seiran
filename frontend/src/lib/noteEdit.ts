import type { Note } from "../api/client";

/** 投稿してから編集できる時間。Bluesky が編集を受け付ける期限に合わせてある（サーバーと同じ値）。 */
const EDIT_WINDOW_MS = 5 * 60 * 1000;

/** 自分の投稿`note`を、`now`の時点で編集できるか。 */
export function canEditNote(note: Note, now: number): boolean {
  return (
    !note.renote &&
    !note.renoteId &&
    note.visibility !== "direct" &&
    !note.editedAt &&
    now - new Date(note.createdAt).getTime() < EDIT_WINDOW_MS
  );
}
