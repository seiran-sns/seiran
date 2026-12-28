import { useEffect, useState, type ReactNode } from "react";
import { useNavigate, useLocation } from "react-router-dom";
import { useTranslation } from "react-i18next";
import { api } from "../../api/client";
import { useStreamingContext } from "../../contexts/StreamingContext";
import Tabs from "../common/Tabs";
import AppShell from "./AppShell";

interface FeatureTab {
  to: string;
  labelKey: string;
  badge?: number;
  /** 件数バッジとは別の「予約投稿がある」印。件数バッジがあればそちらを優先して出す。 */
  dot?: boolean;
}

/** 機能画面（予約投稿・承認待ちフォロー）に共通の枠。最上部に張り付くタブシートで画面間を行き来でき、
 * 選択中のタブをもう一度押すと先頭へスクロールする。タブシートがリスト上端の余白になるので、
 * 先頭行のアイコンに出るフォロースライドスイッチが画面外へ切れない。 */
export default function FeaturesShell({ center }: { center: ReactNode }) {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const { pathname } = useLocation();
  const { followRequestCount, scheduledPostCounts } = useStreamingContext();
  const [isLocked, setIsLocked] = useState(false);

  useEffect(() => {
    api.account.getLock().then((r) => setIsLocked(r.is_locked)).catch(() => {});
  }, []);

  const tabs: FeatureTab[] = [
    {
      to: "/features/scheduled-posts",
      labelKey: "menu.scheduledPosts",
      badge: scheduledPostCounts.failed,
      dot: scheduledPostCounts.pending > 0,
    },
    // 承認制フォロー（鍵アカウント）中だけ出す。承認制をやめた後に残った承認待ちも処理できるよう、
    // 承認待ちがあれば出す。
    ...(isLocked || followRequestCount > 0
      ? [{ to: "/features/follow-requests", labelKey: "menu.followRequests", badge: followRequestCount }]
      : []),
  ];
  const active = tabs.findIndex((tab) => tab.to === pathname);

  return (
    <AppShell
      center={
        <>
          <Tabs
            tabs={tabs.map((tab) => t(`features:${tab.labelKey}`))}
            active={active}
            onChange={(i) => {
              if (i === active) window.scrollTo({ top: 0, behavior: "smooth" });
              else navigate(tabs[i].to);
            }}
            sticky
            top={0}
            badges={tabs.map((tab) => tab.badge)}
            dots={tabs.map((tab) => !!tab.dot)}
          />
          {center}
        </>
      }
    />
  );
}
