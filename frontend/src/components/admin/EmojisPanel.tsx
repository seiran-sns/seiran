import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { api, CustomEmoji, getErrorMessage } from "../../api/client";
import Tabs from "../common/Tabs";
import AddEmojiTab from "./AddEmojiTab";
import EmojiZipTab from "./EmojiZipTab";
import LocalEmojisTab from "./LocalEmojisTab";
import RemoteEmojisTab from "./RemoteEmojisTab";
import panel from "../common/Panel.module.css";
import styles from "../../pages/Admin.module.css";
import { useBackgroundImports } from "../../contexts/BackgroundImportsContext";

const TABS = ["local", "remote", "add", "zip"] as const;

export default function EmojisPanel() {
  const { t } = useTranslation();
  const { emojiImportActive } = useBackgroundImports();
  const [active, setActive] = useState(0);
  const tab = TABS[active];
  // リモートの一覧は件数が多いので、初めて開くまで取りに行かない。
  const [remoteOpened, setRemoteOpened] = useState(false);
  const [emojis, setEmojis] = useState<CustomEmoji[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");

  // 取り直す間も今の一覧を出したままにする（消すとスクロール位置を失う）。
  const reload = useCallback(async () => {
    try {
      setEmojis(await api.admin.listEmojis());
      setError("");
    } catch (e) {
      setError(getErrorMessage(e));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

  // 見えていないシートも外さずに隠す。書きかけの追加フォームやリモートの検索結果を、
  // 別のシートを見て戻ったときに失わないため。
  return (
    <>
      <Tabs
        tabs={TABS.map((name) => t(`admin:emojisPanel.${name}Tab`))}
        active={active}
        onChange={(i) => {
          setActive(i);
          if (TABS[i] === "remote") setRemoteOpened(true);
        }}
        dots={TABS.map((name) => name === "zip" && emojiImportActive)}
      />
      <div className={styles.body}>
        <div hidden={tab !== "local"}>
          {error && <p className={styles.error}>{error}</p>}
          {loading ? (
            <p className={panel.message}>{t("common:loading")}</p>
          ) : (
            <LocalEmojisTab emojis={emojis} setEmojis={setEmojis} reload={reload} active={tab === "local"} />
          )}
        </div>
        <div hidden={tab !== "remote"}>{remoteOpened && <RemoteEmojisTab onImported={reload} />}</div>
        <div hidden={tab !== "add"}>
          <AddEmojiTab emojis={emojis} onAdded={reload} />
        </div>
        <div hidden={tab !== "zip"}>
          <EmojiZipTab onImported={reload} />
        </div>
      </div>
    </>
  );
}
