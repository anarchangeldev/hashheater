// A Philips Hue bridge as the Room page shows it. Pure presentation.

import type { HueStatus } from './api'
import type { DeviceSample } from './types'

/** Mirrors DEVICE_PREFIX in crates/core/src/smart/hue.rs. */
export const isHueDevice = (id: string) => id.startsWith('hue:')

/** The Hue room with the same name as this room, if there is one. */
export function sameNamedRoom(rooms: { id: string; name: string }[], name: string): string | null {
  const wanted = name.trim().toLowerCase()
  if (!wanted) return null
  return rooms.find((r) => r.name.trim().toLowerCase() === wanted)?.id ?? null
}

/** Hue thermometers that can stand in for the room, by their device id. */
export function roomThermometers(devices: Pick<DeviceSample, 'id' | 'name' | 'temp_c'>[]): { id: string; label: string; value: number }[] {
  return devices.flatMap((d) => (isHueDevice(d.id) && d.temp_c ? [{ id: d.id, label: `${d.name} (room thermometer)`, value: d.temp_c.value }] : []))
}

const KIND: Record<string, string> = { cpu: 'CPU', gpu: 'GPU', board: 'BOARD', storage: 'DISK', computer: 'TOTAL' }

/** What a device is, on the Devices page: a Hue thermometer is the room's, not the board's. */
export const kindLabel = (d: Pick<DeviceSample, 'id' | 'kind'>) => (isHueDevice(d.id) ? 'ROOM' : (KIND[d.kind] ?? d.kind.toUpperCase()))

/** The room the list shows: the one just picked, else the chosen one, else the one named like this
 *  room. '' (the hint) while the bridge hasn't listed it: Hue is off, or its rooms are still read. */
export function roomShown(h: Pick<HueStatus, 'room_id' | 'rooms'>, picked: string | null, name: string): string {
  const id = picked ?? h.room_id ?? sameNamedRoom(h.rooms, name)
  return h.rooms.find((r) => r.id === id)?.id ?? ''
}

/** What the list of the bridge's rooms says before one is chosen. */
export const roomsHint = (h: Pick<HueStatus, 'enabled' | 'rooms'>) =>
  h.rooms.length ? 'Choose the room' : h.enabled ? 'Reading the rooms…' : 'Turn the bridge on to see its rooms'

/** What the bridge sees in the chosen room, in one line. */
export function seenLine({ seen, room_id, rooms }: Pick<HueStatus, 'seen' | 'room_id' | 'rooms'>): string {
  if (!seen) return 'Nothing read yet'
  if (!rooms.some((r) => r.id === room_id)) return 'Choose its room to see the lamps there'
  const parts = [seen.lit ? `💡 ${seen.lit} lamp${seen.lit === 1 ? '' : 's'} lit` : 'No lamp lit']
  if (seen.temperature_c != null) parts.push(`🌡️ ${seen.temperature_c.toFixed(1)} °C`)
  return parts.join(' · ')
}
