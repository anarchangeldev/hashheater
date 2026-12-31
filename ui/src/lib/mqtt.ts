// What the MQTT card sends when the broker is saved.
import type { MqttChange } from './api'

export interface BrokerForm {
  host: string
  port: number
  user: string
  password: string
  /** The password field was typed in since the broker was shown. */
  passwordTouched: boolean
}

/** A password that wasn't touched is left out, which keeps the saved one;
 *  one emptied on purpose is sent empty, which clears it. */
export function brokerChange(form: BrokerForm, enabled: boolean): MqttChange {
  const change: MqttChange = { enabled, host: form.host.trim(), port: form.port, user: form.user.trim() }
  if (form.passwordTouched) change.password = form.password
  return change
}
