export interface SettingsMenuItem {
  to?: string;
  icon: string;
  labelKey: string;
  disabled?: boolean;
  badge?: number;
  /** 件数の無い「続いている処理がある」印（明滅する赤丸）。 */
  dot?: boolean;
}

export const SETTINGS_MENU_ITEMS: SettingsMenuItem[] = [
  { to: "/settings/account", icon: "🔐", labelKey: "menu.account" },
  { to: "/settings/profile", icon: "🪪", labelKey: "menu.profile" },
  { to: "/settings/mutes-blocks", icon: "🚫", labelKey: "menu.mutesBlocks" },
  { to: "/settings/privacy", icon: "🔒", labelKey: "menu.privacy" },
  { to: "/settings/guides", icon: "🔕", labelKey: "menu.guides" },
  { to: "/settings/lists", icon: "📋", labelKey: "menu.lists" },
  { to: "/settings/appearance", icon: "🎨", labelKey: "menu.appearance" },
  { to: "/settings/app-tokens", icon: "🔑", labelKey: "menu.appTokens" },
  { to: "/settings/app-passwords", icon: "🗝️", labelKey: "menu.appPasswords" },
  { to: "/settings/follow-import", icon: "🚚", labelKey: "menu.followImport" },
];
