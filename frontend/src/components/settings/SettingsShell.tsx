import type { ReactNode } from "react";
import { useLocation, useNavigate } from "react-router-dom";
import { useTranslation } from "react-i18next";
import AppShell from "../layout/AppShell";
import Tabs from "../common/Tabs";
import { useMigrationImportActive } from "../../hooks/useMigrationImport";
import { useBackgroundImports } from "../../contexts/BackgroundImportsContext";
import { SETTINGS_MENU_ITEMS } from "./settingsMenuItems";

/** 設定の各画面に共通の枠。最上部に張り付くタブシートで画面間を行き来でき、選択中のタブを
 * もう一度押すと先頭へスクロールする。 */
export default function SettingsShell({ center, right }: { center: ReactNode; right?: ReactNode }) {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const { pathname } = useLocation();
  const migrationImportActive = useMigrationImportActive();
  const { followImportActive } = useBackgroundImports();

  const active = SETTINGS_MENU_ITEMS.findIndex((item) => item.to === pathname);
  const dots = SETTINGS_MENU_ITEMS.map(
    (item) => item.to === "/settings/follow-import" && (migrationImportActive || followImportActive),
  );

  return (
    <AppShell
      center={
        <>
          <Tabs
            tabs={SETTINGS_MENU_ITEMS.map((item) => t(`account:${item.labelKey}`))}
            active={active}
            onChange={(i) => {
              const to = SETTINGS_MENU_ITEMS[i].to;
              if (!to) return;
              if (i === active) window.scrollTo({ top: 0, behavior: "smooth" });
              else navigate(to);
            }}
            sticky
            top={0}
            scrollable
            dots={dots}
          />
          {center}
        </>
      }
      right={right}
    />
  );
}
