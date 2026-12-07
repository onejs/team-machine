import { useEffect, useState } from 'react'
import {
  SupportStore,
  type SupportEntitlement,
  type SupportProduct,
} from '../../../native/SupportStoreHost/SupportStore.swift'
import { SUPPORT_PRODUCT_ID } from './supportApi'
import { setSupporterActive, supportPurchasable } from './supportState'

export type { SupportEntitlement, SupportProduct }

const none: SupportEntitlement = { active: false, originalTransactionId: '', expiresAt: 0, jws: '' }

const record = (entitlement: SupportEntitlement) => {
  setSupporterActive(entitlement.active)
  return entitlement
}

export const readSupportEntitlement = async () =>
  supportPurchasable ? record(await SupportStore.entitlement(SUPPORT_PRODUCT_ID)) : none

export function useSupport() {
  const [product, setProduct] = useState<SupportProduct>()
  const [entitlement, setEntitlement] = useState<SupportEntitlement>()
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    if (!supportPurchasable) return
    const stop = SupportStore.onEntitlement((next) => setEntitlement(record(next)))
    readSupportEntitlement().then(setEntitlement, (reason) => setError(errorText(reason)))
    SupportStore.product(SUPPORT_PRODUCT_ID).then(setProduct, (reason) => setError(errorText(reason)))
    return stop
  }, [])

  const run = (action: (id: string) => Promise<SupportEntitlement>) => {
    setBusy(true)
    setError('')
    action(SUPPORT_PRODUCT_ID)
      .then((next) => setEntitlement(record(next)), (reason) => setError(errorText(reason)))
      .finally(() => setBusy(false))
  }

  return {
    product,
    entitlement,
    error,
    busy,
    purchase: () => run(SupportStore.purchase),
    restore: () => run(SupportStore.restore),
  }
}

const errorText = (reason: unknown) => (reason instanceof Error ? reason.message : String(reason))
