import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { api, FollowListItem, getErrorMessage } from "../api/client";
import FeaturesShell from "../components/layout/FeaturesShell";
import UserListRow from "../components/note/UserListRow";
import { useStreamingContext } from "../contexts/StreamingContext";
import { useToast } from "../contexts/ToastContext";
import panel from "../components/common/Panel.module.css";
import styles from "./FollowRequestsSettings.module.css";

/** 設定画面「承認待ちフォロー」（承認制フォロー中のみメニューに出現）。
 * 一覧の【承認】/【拒否】操作を行う。実際のATPコミット/AP Accept・Reject送信は
 * バックエンド（`follow_approval`）が担う。 */
export default function FollowRequestsSettingsPage() {
  const { t } = useTranslation();
  const { showError } = useToast();
  const { refreshFollowRequestCount } = useStreamingContext();

  const [items, setItems] = useState<FollowListItem[] | null>(null);
  const [loading, setLoading] = useState(true);
  const [actionLoadingId, setActionLoadingId] = useState<string | null>(null);

  const load = useCallback(() => {
    setLoading(true);
    api.followRequests
      .list()
      .then(setItems)
      .catch((e) => showError(getErrorMessage(e)))
      .finally(() => setLoading(false));
  }, [showError]);

  useEffect(() => {
    load();
  }, [load]);

  async function accept(item: FollowListItem) {
    setActionLoadingId(item.actor_id);
    try {
      await api.followRequests.accept(item.actor_id);
      setItems((prev) => prev?.filter((a) => a.actor_id !== item.actor_id) ?? null);
      refreshFollowRequestCount();
    } catch (e) {
      showError(getErrorMessage(e));
    } finally {
      setActionLoadingId(null);
    }
  }

  async function reject(item: FollowListItem) {
    setActionLoadingId(item.actor_id);
    try {
      await api.followRequests.reject(item.actor_id);
      setItems((prev) => prev?.filter((a) => a.actor_id !== item.actor_id) ?? null);
      refreshFollowRequestCount();
    } catch (e) {
      showError(getErrorMessage(e));
    } finally {
      setActionLoadingId(null);
    }
  }

  const center = (
    <>
      {loading && <p className={panel.message}>{t("common:loading")}</p>}
      {!loading && items && items.length === 0 && (
        <p className={panel.message}>{t("account:followRequestsSettings.empty")}</p>
      )}

      {!loading && items && items.length > 0 && (
        <div>
          {items.map((item) => (
            <UserListRow
              key={item.actor_id}
              actorId={item.actor_id}
              username={item.username}
              domain={item.domain}
              displayName={item.display_name}
              avatarUrl={item.avatar_url}
              emojis={item.emojis}
              acct={`@${item.username}${item.domain && item.domain !== window.location.hostname ? `@${item.domain}` : ""}`}
              actions={
                <div className={styles.actions}>
                  <button
                    type="button"
                    className={styles.acceptBtn}
                    disabled={actionLoadingId === item.actor_id}
                    onClick={() => accept(item)}
                  >
                    {t("account:followRequestsSettings.acceptButton")}
                  </button>
                  <button
                    type="button"
                    className={styles.rejectBtn}
                    disabled={actionLoadingId === item.actor_id}
                    onClick={() => reject(item)}
                  >
                    {t("account:followRequestsSettings.rejectButton")}
                  </button>
                </div>
              }
            />
          ))}
        </div>
      )}
    </>
  );

  return <FeaturesShell center={center} />;
}
