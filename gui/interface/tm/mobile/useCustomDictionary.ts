import { useEffect, useState } from 'react'
import { speechConfigWithCustomDictionary } from '~/features/tm/spawnModel'
import { normalizeCustomDictionary } from '~/interface/tm/sttTypes'
import { useTeamMachineSpeech } from '~/features/tm/store'
import { useConformanceScenario } from '~/features/tm/conformanceScenarioContext'

function conformanceWordsFor(state: string | undefined): string[] | undefined {
  if (state === 'dictionary-populated') return ['SootSim conformance']
  if (state === 'dictionary-empty') return []
  return undefined
}

// the custom words dictation favors, with the draft that adds the next one.
export function useCustomDictionary() {
  const speech = useTeamMachineSpeech()
  const conformanceState = useConformanceScenario()?.drive?.scenarioState
  const [conformanceWords, setConformanceWords] = useState(() => conformanceWordsFor(conformanceState))
  const [draft, setDraft] = useState('')
  const words = conformanceWords ?? normalizeCustomDictionary(speech.speechConfig.custom_dictionary)

  useEffect(() => {
    setConformanceWords(conformanceWordsFor(conformanceState))
  }, [conformanceState])

  async function save(next: string[]) {
    if (conformanceWords) {
      setConformanceWords(next)
      return
    }
    await speech.saveSpeechConfig(speechConfigWithCustomDictionary(speech.speechConfig, next))
  }

  async function add() {
    const next = normalizeCustomDictionary([...words, draft])
    setDraft('')
    if (next.length !== words.length) await save(next)
  }

  async function remove(word: string) {
    const key = word.toLowerCase()
    await save(words.filter((item) => item.toLowerCase() !== key))
  }

  return { words, draft, setDraft, canAdd: !!draft.trim(), add, remove }
}
