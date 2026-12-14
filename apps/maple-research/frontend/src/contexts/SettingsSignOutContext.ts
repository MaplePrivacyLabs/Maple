import { createContext, useContext } from "react";

export type SettingsSignOutContextValue = {
  signOut: () => void;
  isSigningOut: boolean;
};

export const SettingsSignOutContext = createContext<SettingsSignOutContextValue | null>(null);

export function useSettingsSignOut(): SettingsSignOutContextValue | null {
  return useContext(SettingsSignOutContext);
}
