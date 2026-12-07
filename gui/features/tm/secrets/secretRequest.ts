import { Alert } from '~/interface/platform/alert'
import { answerInboxItem } from '../inbox/inboxActions'
import type { InboxPayload } from '../inboxPayload'
import { encryptionRandomBytes } from '../encryption/random'
import { sealSecret } from './sealSecret'
import { readSecret, saveSecret, secretStoreAvailable } from './secretStore'

type SecretRequestItem = { item_id: string; payload?: InboxPayload | null }

const APPROVE = 'Approve with Face ID'
const DENY = 'Deny'

/// a `tm app secret` question's choices. none once nobody is waiting on it: the
/// command that holds the key has gone. the approve choice exists only where
/// the passwords are, on the phone.
export function secretRequestChoices(item: SecretRequestItem): { label: string }[] {
  if (!item.payload?.secret_request || item.payload.awaiting_answer === false) return []
  return (secretStoreAvailable ? [APPROVE, DENY] : [DENY]).map((label) => ({ label }))
}

/// answers the choice at `index` of secretRequestChoices. approving reads the
/// saved password behind Face ID (or asks for it once when none is saved) and
/// sends it sealed to the asking command; false when nothing was sent.
export async function answerSecretRequest(item: SecretRequestItem, index: number): Promise<boolean> {
  const request = item.payload?.secret_request
  const label = secretRequestChoices(item)[index]?.label
  if (!request || !label) return false
  if (label === DENY) return answerInboxItem({ id: item.item_id, text: 'Denied' })
  const secret =
    (await readSecret(request.name, `Share “${request.name}” with an agent`).catch(() => null)) ??
    (await promptForSecret(request.name))
  if (secret == null) return false
  return answerInboxItem({
    id: item.item_id,
    text: sealSecret(request.public_key, item.item_id, secret, encryptionRandomBytes),
  })
}

function promptForSecret(name: string): Promise<string | null> {
  return new Promise((resolve) => {
    Alert.prompt(
      `No “${name}” password saved`,
      'Type it to send it once, or save it on this phone for next time.',
      [
        { text: 'Cancel', style: 'cancel', onPress: () => resolve(null) },
        { text: 'Send Once', onPress: (value?: string) => resolve(value || null) },
        {
          text: 'Save and Send',
          isPreferred: true,
          onPress: (value?: string) => {
            if (!value) return resolve(null)
            void saveSecret(name, value).finally(() => resolve(value))
          },
        },
      ],
      'secure-text'
    )
  })
}
