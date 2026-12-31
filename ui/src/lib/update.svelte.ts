// The app's update, offered in the banner and in Settings: one truth for both.
// Desktop app only.

import { checkUpdate, installUpdate, type UpdateInfo } from './desktop'

export const update = $state({ info: null as UpdateInfo | null, installing: false, error: '' })

export async function check(): Promise<UpdateInfo> {
  return (update.info = await checkUpdate())
}

export async function install() {
  update.installing = true
  update.error = ''
  try {
    await installUpdate() // the app restarts when done
  } catch (e) {
    update.error = String(e)
    update.installing = false
  }
}
