import type {
  SupportEntitlement,
  SupportProduct,
} from '../../../native/SupportStoreHost/SupportStore.swift'

export type { SupportEntitlement, SupportProduct }

// the subscription is sold through the App Store, so the web app never holds one.
const none: SupportEntitlement = { active: false, originalTransactionId: '', expiresAt: 0, jws: '' }

export const readSupportEntitlement = async () => none

export function useSupport() {
  return {
    product: undefined as SupportProduct | undefined,
    entitlement: none as SupportEntitlement | undefined,
    error: '',
    busy: false,
    purchase: () => {},
    restore: () => {},
  }
}
