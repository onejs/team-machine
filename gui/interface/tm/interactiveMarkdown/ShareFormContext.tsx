'use client'

import { One } from 'one'
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from 'react'
import {
  formatShareAnswerSummary,
  isShareFormValid,
  type ShareDraftMap,
} from './formModel'
import type {
  PickerKind,
  PickerOptionMeta,
  PickerRegistration,
  ShareAnswerData,
  ShareAnswerValue,
  ShareItemSize,
} from './types'

export { formatShareAnswerSummary, isShareFormValid, type ShareDraftMap }

export type ShareFormState = {
  readonly shareId: string
  readonly shareDigest: string
  readonly answers: Readonly<ShareDraftMap>
  readonly pickers: readonly PickerRegistration[]
  readonly hasPickers: boolean
  readonly readOnly: boolean
  readonly draftSaved: boolean
  readonly submitting: boolean
  readonly submitError?: string
  readonly note: string
  readonly canSubmit: boolean
  readonly summaryText: string
  readonly tallyText: string
  readonly answeredAtMs?: number | null
  readonly submittedData?: ShareAnswerData | null
  registerPicker: (registration: Omit<PickerRegistration, 'options'>) => void
  unregisterPicker: (id: string) => void
  registerOption: (pickerId: string, option: PickerOptionMeta) => void
  unregisterOption: (pickerId: string, value: string) => void
  setAnswer: (pickerId: string, value: ShareAnswerValue) => void
  toggleMultiOption: (pickerId: string, value: string, max?: number) => void
  setNote: (note: string) => void
  submit: (overrideNote?: string) => Promise<boolean>
}

export type PickerContextValue = {
  readonly pickerId: string
  readonly kind: PickerKind
  readonly size: ShareItemSize
  readonly readOnly: boolean
  readonly inGrid?: boolean
  readonly max?: number
  isSelected: (value: string) => boolean
  select: (value: string) => void
  registerOption: (option: PickerOptionMeta) => void
  unregisterOption: (value: string) => void
}

export type ContainerLayoutContextValue = {
  readonly size: ShareItemSize
  readonly inGrid?: boolean
}

const ShareFormContext = createContext<ShareFormState | null>(null)
const PickerContext = createContext<PickerContextValue | null>(null)
const ContainerLayoutContext = createContext<ContainerLayoutContextValue | null>(null)

export function useShareForm(): ShareFormState | null {
  return useContext(ShareFormContext)
}

export function usePickerOption(value: string, label: string, selectable = true) {
  const context = useContext(PickerContext)
  const picker = selectable ? context : null
  const register = picker?.registerOption
  const unregister = picker?.unregisterOption

  useEffect(() => {
    register?.({ value, label })
  }, [label, register, value])
  useEffect(() => () => unregister?.(value), [unregister, value])

  return picker
}

export function useContainerLayout(): ContainerLayoutContextValue | null {
  return useContext(ContainerLayoutContext)
}

export function PickerContextProvider({
  value,
  children,
}: {
  value: PickerContextValue
  children: ReactNode
}) {
  return <PickerContext.Provider value={value}>{children}</PickerContext.Provider>
}

export function ContainerLayoutProvider({
  size,
  inGrid,
  children,
}: {
  size: ShareItemSize
  inGrid?: boolean
  children: ReactNode
}) {
  const value = useMemo(() => ({ size, inGrid }), [inGrid, size])
  return (
    <ContainerLayoutContext.Provider value={value}>
      {children}
    </ContainerLayoutContext.Provider>
  )
}

const DRAFT_STORAGE_PREFIX = 'tm:share-draft:v1:'

function draftKey(shareId: string, shareDigest: string): string {
  return `${DRAFT_STORAGE_PREFIX}${shareId}:${shareDigest.slice(0, 16)}`
}

async function readSavedDraft(key: string): Promise<{ answers?: ShareDraftMap; note?: string } | null> {
  try {
    let raw: string | null | undefined = null
    if (One.platform === 'web' && typeof localStorage !== 'undefined') {
      raw = localStorage.getItem(key)
    } else if (One.Storage?.getItem) {
      raw = await One.Storage.getItem(key)
    }
    if (!raw) return null
    const parsed: unknown = JSON.parse(raw)
    if (!parsed || typeof parsed !== 'object') return null
    const record = parsed as Record<string, unknown>
    const answers =
      record.answers && typeof record.answers === 'object' && !Array.isArray(record.answers)
        ? (record.answers as ShareDraftMap)
        : undefined
    const note = typeof record.note === 'string' ? record.note : undefined
    return { answers, note }
  } catch {
    return null
  }
}

async function writeSavedDraft(key: string, answers: ShareDraftMap, note: string): Promise<void> {
  try {
    const serialized = JSON.stringify({ answers, note })
    if (One.platform === 'web' && typeof localStorage !== 'undefined') {
      localStorage.setItem(key, serialized)
    } else if (One.Storage?.setItem) {
      await One.Storage.setItem(key, serialized)
    }
  } catch {
    // storage quota or unavailable storage should never block interaction
  }
}

async function removeSavedDraft(key: string): Promise<void> {
  try {
    if (One.platform === 'web' && typeof localStorage !== 'undefined') {
      localStorage.removeItem(key)
    } else if (One.Storage?.removeItem) {
      await One.Storage.removeItem(key)
    }
  } catch {
    // ignore cleanup failures
  }
}

export function ShareFormProvider({
  shareId,
  shareDigest,
  answeredAtMs,
  submittedData,
  onSubmit,
  children,
}: {
  shareId: string
  shareDigest: string
  answeredAtMs?: number | null
  submittedData?: ShareAnswerData | null
  onSubmit?: (payload: {
    text: string
    answerData: ShareAnswerData
  }) => Promise<boolean> | boolean
  children: ReactNode
}) {
  const key = useMemo(() => draftKey(shareId, shareDigest), [shareId, shareDigest])
  const readOnly = !onSubmit || answeredAtMs != null || submittedData != null

  const [pickerDefs, setPickerDefs] = useState<Omit<PickerRegistration, 'options'>[]>([])
  const [optionsByPicker, setOptionsByPicker] = useState(() => new Map<string, PickerOptionMeta[]>())
  const pickers = useMemo<PickerRegistration[]>(
    () =>
      pickerDefs.map((def) => ({
        ...def,
        options: optionsByPicker.get(def.id) ?? [],
      })),
    [optionsByPicker, pickerDefs],
  )
  const [userDraft, setUserDraft] = useState<ShareDraftMap>({})
  const [note, setNoteState] = useState(submittedData?.note ?? '')
  const [draftSaved, setDraftSaved] = useState(false)
  const [submitting, setSubmitting] = useState(false)
  const [submitError, setSubmitError] = useState<string>()
  const [receipt, setReceipt] = useState<{ key: string; data: ShareAnswerData }>()
  const draftRef = useRef<{ key: string; answers: ShareDraftMap; note: string }>({
    key,
    answers: {},
    note: '',
  })
  const submitPending = useRef(false)

  const localSubmitted = receipt?.key === key ? receipt.data : undefined
  const settledData = submittedData ?? localSubmitted
  const effectiveReadOnly = readOnly || localSubmitted != null

  // hydrate saved device draft for this exact shareId + content digest
  useEffect(() => {
    let active = true
    if (effectiveReadOnly) {
      setDraftSaved(false)
      return
    }
    if (draftRef.current.key !== key) {
      draftRef.current = { key, answers: {}, note: '' }
      setUserDraft({})
      setNoteState('')
      setDraftSaved(false)
    }
    const initial = draftRef.current
    void readSavedDraft(key).then((saved) => {
      if (!active || !saved || draftRef.current !== initial) return
      const answers = saved.answers ?? {}
      const note = saved.note ?? ''
      draftRef.current = { key, answers, note }
      setUserDraft(answers)
      setNoteState(note)
      setDraftSaved(Object.keys(answers).length > 0 || note !== '')
    })
    return () => {
      active = false
    }
  }, [key, effectiveReadOnly])

  const registerPicker = useCallback((registration: Omit<PickerRegistration, 'options'>) => {
    setPickerDefs((prev) => {
      const index = prev.findIndex((item) => item.id === registration.id)
      if (index === -1) {
        return [...prev, registration]
      }
      const existing = prev[index]!
      if (
        existing.kind === registration.kind &&
        existing.prompt === registration.prompt &&
        existing.required === registration.required &&
        existing.min === registration.min &&
        existing.max === registration.max &&
        existing.yesLabel === registration.yesLabel &&
        existing.noLabel === registration.noLabel
      ) {
        return prev
      }
      const next = [...prev]
      next[index] = registration
      return next
    })
  }, [])

  const unregisterPicker = useCallback((id: string) => {
    setPickerDefs((prev) => {
      const next = prev.filter((item) => item.id !== id)
      return next.length === prev.length ? prev : next
    })
  }, [])

  const registerOption = useCallback((pickerId: string, option: PickerOptionMeta) => {
    setOptionsByPicker((prev) => {
      const existing = prev.get(pickerId) ?? []
      const optionIndex = existing.findIndex((item) => item.value === option.value)
      if (optionIndex !== -1) {
        const current = existing[optionIndex]!
        if (current.label === option.label) {
          return prev
        }
        const options = [...existing]
        options[optionIndex] = option
        return new Map(prev).set(pickerId, options)
      }
      return new Map(prev).set(pickerId, [...existing, option])
    })
  }, [])

  const unregisterOption = useCallback((pickerId: string, value: string) => {
    setOptionsByPicker((prev) => {
      const existing = prev.get(pickerId)
      if (!existing) return prev
      const options = existing.filter((item) => item.value !== value)
      if (options.length === existing.length) return prev
      return new Map(prev).set(pickerId, options)
    })
  }, [])

  // every picker starts unanswered; only the person's own draft (or the settled receipt) fills it
  const answers = useMemo<ShareDraftMap>(() => {
    if (settledData) {
      return { ...settledData.answers }
    }
    const merged: ShareDraftMap = Object.create(null)
    for (const picker of pickers) {
      merged[picker.id] = Object.hasOwn(userDraft, picker.id)
        ? userDraft[picker.id]!
        : picker.kind === 'multi'
          ? []
          : null
    }
    return merged
  }, [pickers, settledData, userDraft])

  const persistDraft = useCallback(
    (nextDraft: ShareDraftMap, nextNote: string) => {
      draftRef.current = { key, answers: nextDraft, note: nextNote }
      setUserDraft(nextDraft)
      setNoteState(nextNote)
      setDraftSaved(true)
      void writeSavedDraft(key, nextDraft, nextNote)
    },
    [key],
  )

  const setAnswer = useCallback(
    (pickerId: string, value: ShareAnswerValue) => {
      if (effectiveReadOnly || submitPending.current) return
      setSubmitError(undefined)
      const draft = draftRef.current
      persistDraft({ ...draft.answers, [pickerId]: value }, draft.note)
    },
    [effectiveReadOnly, persistDraft],
  )

  const toggleMultiOption = useCallback(
    (pickerId: string, value: string, max?: number) => {
      if (effectiveReadOnly || submitPending.current) return
      const draft = draftRef.current
      const current = draft.answers[pickerId] ?? answers[pickerId]
      const values = Array.isArray(current) ? current : []
      const exists = values.includes(value)
      if (!exists && max != null && values.length >= max) return
      const next = exists ? values.filter((item) => item !== value) : [...values, value]
      setSubmitError(undefined)
      persistDraft({ ...draft.answers, [pickerId]: next }, draft.note)
    },
    [answers, effectiveReadOnly, persistDraft],
  )

  const setNote = useCallback(
    (nextNote: string) => {
      if (effectiveReadOnly || submitPending.current) return
      persistDraft(draftRef.current.answers, nextNote)
    },
    [effectiveReadOnly, persistDraft],
  )

  const { tally, summary } = useMemo(
    () => formatShareAnswerSummary(pickers, answers, settledData?.note ?? note),
    [answers, note, pickers, settledData?.note],
  )

  const canSubmit = useMemo(
    () => !effectiveReadOnly && !submitting && (isShareFormValid(pickers, answers) || note.trim().length > 0),
    [answers, effectiveReadOnly, note, pickers, submitting],
  )

  const submit = useCallback(
    async (overrideNote?: string): Promise<boolean> => {
      if (!onSubmit || effectiveReadOnly || submitPending.current) return false
      const finalNote = (overrideNote ?? note).trim()
      // a written note always sends, with whatever choices are made; only a
      // bare submit needs every required choice.
      const complete = isShareFormValid(pickers, answers)
      if (!complete && !finalNote) return false
      const chosen = complete ? answers : chosenAnswers(answers)
      const answerData: ShareAnswerData = {
        version: 1,
        shareDigest,
        answers: { ...chosen },
        ...(finalNote ? { note: finalNote } : {}),
      }
      const chosenPickers = complete ? pickers : pickers.filter((picker) => picker.id in chosen)
      const text = chosenPickers.length === 0 ? finalNote : formatShareAnswerSummary(chosenPickers, chosen, finalNote).summary
      submitPending.current = true
      setSubmitting(true)
      setSubmitError(undefined)
      let submitted = false
      try {
        const ok = await onSubmit({ text, answerData })
        if (!ok) {
          setSubmitError('Could not send decisions')
        } else {
          setReceipt({ key, data: answerData })
          setDraftSaved(false)
          void removeSavedDraft(key)
          submitted = true
        }
      } catch (error) {
        setSubmitError(error instanceof Error ? error.message : 'Could not send decisions')
      }
      submitPending.current = false
      setSubmitting(false)
      return submitted
    },
    [answers, effectiveReadOnly, key, note, onSubmit, pickers, shareDigest],
  )

  const value = useMemo<ShareFormState>(
    () => ({
      shareId,
      shareDigest,
      answers,
      pickers,
      hasPickers: pickers.length > 0,
      readOnly: effectiveReadOnly,
      draftSaved,
      submitting,
      submitError,
      note: settledData?.note ?? note,
      canSubmit,
      summaryText: summary,
      tallyText: tally,
      answeredAtMs,
      submittedData: settledData,
      registerPicker,
      unregisterPicker,
      registerOption,
      unregisterOption,
      setAnswer,
      toggleMultiOption,
      setNote,
      submit,
    }),
    [
      answeredAtMs,
      answers,
      canSubmit,
      draftSaved,
      effectiveReadOnly,
      note,
      pickers,
      registerOption,
      registerPicker,
      setAnswer,
      setNote,
      settledData,
      shareDigest,
      shareId,
      submit,
      submitError,
      submitting,
      summary,
      tally,
      toggleMultiOption,
      unregisterOption,
      unregisterPicker,
    ],
  )

  return <ShareFormContext.Provider value={value}>{children}</ShareFormContext.Provider>
}

function chosenAnswers(answers: Readonly<ShareDraftMap>): ShareDraftMap {
  return Object.fromEntries(
    Object.entries(answers).filter(([, value]) => (Array.isArray(value) ? value.length > 0 : value !== '' && value != null)),
  )
}
