// Calls into the desktop app (Tauri). Only available inside the HashHeater
// app window; in a normal browser these report `isDesktop() === false`.

declare global {
  interface Window {
    __HASHHEATER_DESKTOP__?: boolean
    __TAURI__?: { core: { invoke: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T> } }
  }
}

export const isDesktop = () => Boolean(window.__HASHHEATER_DESKTOP__ && window.__TAURI__?.core?.invoke)

function invoke<T>(cmd: string): Promise<T> {
  if (!isDesktop()) return Promise.reject(new Error('only in the desktop app'))
  return window.__TAURI__!.core.invoke<T>(cmd)
}

export interface UpdateInfo {
  available: boolean
  current: string
  version: string | null
  notes: string | null
}

export const startCore = () => invoke<void>('start_core')
/** Open a page of this HashHeater (e.g. "/", "/metrics") in the default browser. */
export const openInBrowser = (path: string) => window.__TAURI__!.core.invoke<void>('open_in_browser', { path })
/** Whether the app starts with the computer; rejects in a test copy of the app. */
export const getAutostart = () => invoke<boolean>('autostart')
/** Turn it on or off; resolves to what it is now. */
export const setAutostart = (on: boolean) => window.__TAURI__!.core.invoke<boolean>('set_autostart', { on })
export const openDataFolder = () => invoke<void>('open_data_folder')
export const checkUpdate = () => invoke<UpdateInfo>('check_update')
/** Downloads, verifies the signature, installs and restarts the app. */
export const installUpdate = () => invoke<void>('install_update')
