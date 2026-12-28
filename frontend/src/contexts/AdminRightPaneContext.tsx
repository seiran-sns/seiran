import { createContext, ReactNode, useContext, useState } from "react";

// 値と設定関数を別の context に分ける。マウスを動かすたびに右ペインの中身が変わっても、
// 設定する側（数千件の絵文字を並べた中央ペイン）を描き直さないため。
const ContentContext = createContext<ReactNode>(null);
const SetContentContext = createContext<(content: ReactNode) => void>(() => {});

/** 管理画面の右ペインに、中央のパネルから内容を出せるようにする。 */
export function AdminRightPaneProvider({ children }: { children: ReactNode }) {
  const [content, setContent] = useState<ReactNode>(null);
  return (
    <SetContentContext.Provider value={setContent}>
      <ContentContext.Provider value={content}>{children}</ContentContext.Provider>
    </SetContentContext.Provider>
  );
}

/** 右ペインの内容を差し替える関数。`null` で既定の内容に戻す。 */
export function useSetAdminRightPane() {
  return useContext(SetContentContext);
}

/** 右ペインの表示部分。パネルが内容を出していなければ `fallback`。 */
export function AdminRightPane({ fallback }: { fallback: ReactNode }) {
  return <>{useContext(ContentContext) ?? fallback}</>;
}
