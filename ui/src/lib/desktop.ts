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
export const checkUpdate = () => invoke<UpdateInfo>('check_update')
/** Downloads, verifies the signature, installs and restarts the app. */
export const installUpdate = () => invoke<void>('install_update')
