import { useCallback, useEffect, useMemo, useState } from 'react'
import type { MachineRow } from '~/features/tm/zeroSchema'
import {
  filterOverviewByMachines,
  overviewMachines,
  overviewSessionAccounts,
  overviewWorkspaces,
  sameCardFilterMeta,
  sessionAccountName,
  type OverviewCard,
} from '../../overviewModel'
import { overviewModelCompanies, overviewSessionModels, sessionCompany, sessionModel } from '../../modelLogoData'
import { useHeldValue, useStableValue } from '../useStableMenuActions'

// the board's machine, provider, model and account filters. the machine filter
// is a multi-select: empty means all machines; selected ids are ORed together,
// then composed with the workspace filter (AND on the board).
export function useOverviewFilterSelection() {
  const [selectedMachineIds, setSelectedMachineIds] = useState<string[]>([])
  const [selectedCompany, setSelectedCompany] = useState<string>('all')
  const [selectedModel, setSelectedModel] = useState<string>('all')
  const [selectedAccount, setSelectedAccount] = useState<string>('all')
  return {
    selectedMachineIds,
    setSelectedMachineIds,
    selectedCompany,
    setSelectedCompany,
    selectedModel,
    setSelectedModel,
    selectedAccount,
    setSelectedAccount,
  }
}

type OverviewFilterSelection = ReturnType<typeof useOverviewFilterSelection>

// narrows the displayed cards provider → model → account → machine, deriving
// each menu's options from the cards the earlier filters leave, and drops a
// selection whose option leaves the board.
export function useOverviewBoardFilters(
  displayCards: OverviewCard[],
  machineRows: readonly MachineRow[],
  {
    selectedMachineIds,
    setSelectedMachineIds,
    selectedCompany,
    setSelectedCompany,
    selectedModel,
    setSelectedModel,
    selectedAccount,
    setSelectedAccount,
  }: OverviewFilterSelection,
) {
  // the filter menu's lists only depend on static session/workspace metadata;
  // holding the input array while those fields are unchanged skips 5 O(N) scans
  // and 5 deep equality checks on every activity/summary tick.
  const displayFilterCards = useFilterMetaCards(displayCards)
  const modelCompanies = useStableValue(useMemo(
    () => overviewModelCompanies(displayFilterCards),
    [displayFilterCards]
  ))
  const sessionModels = useStableValue(useMemo(
    () => overviewSessionModels(displayFilterCards),
    [displayFilterCards]
  ))
  const providerFilteredCards = useMemo(
    () =>
      selectedCompany === 'all'
        ? displayCards
        : displayCards.filter((card) => sessionCompany(card.session) === selectedCompany),
    [displayCards, selectedCompany]
  )
  const modelFilteredCards = useMemo(
    () =>
      selectedModel === 'all'
        ? providerFilteredCards
        : providerFilteredCards.filter((card) => sessionModel(card.session) === selectedModel),
    [providerFilteredCards, selectedModel]
  )
  const modelFilterCards = useFilterMetaCards(
    modelFilteredCards === displayCards ? displayFilterCards : modelFilteredCards,
  )
  // accounts come from the model-filtered set, the same way machines do, so the
  // menu only ever offers accounts that are actually on the board you are looking at.
  const sessionAccounts = useStableValue(useMemo(
    () => overviewSessionAccounts(modelFilterCards),
    [modelFilterCards]
  ))
  const accountFilteredCards = useMemo(
    () =>
      selectedAccount === 'all'
        ? modelFilteredCards
        : modelFilteredCards.filter((card) => sessionAccountName(card.session) === selectedAccount),
    [modelFilteredCards, selectedAccount]
  )
  const accountFilterCards = useFilterMetaCards(
    accountFilteredCards === modelFilteredCards ? modelFilterCards : accountFilteredCards,
  )
  const workspaces = useStableValue(useMemo(() => overviewWorkspaces(accountFilterCards), [accountFilterCards]))
  // machine chips derive from the model-filtered set; the
  // machine filter then applies to the board alongside the workspace filter.
  // held by content: the machine chips rebuild from every card tick.
  const machineList = useStableValue(useMemo(
    () => overviewMachines(accountFilterCards, machineRows),
    [accountFilterCards, machineRows]
  ))
  const boardCards = useMemo(
    () => filterOverviewByMachines(accountFilteredCards, selectedMachineIds),
    [accountFilteredCards, selectedMachineIds]
  )
  const toggleMachine = useCallback((machineId: string) => {
    setSelectedMachineIds((current) =>
      current.includes(machineId)
        ? current.filter((id) => id !== machineId)
        : [...current, machineId]
    )
  }, [setSelectedMachineIds])
  // Drop selections that leave the fleet. If every selection disappears, the
  // empty set naturally returns the board to its all-machines default.
  useEffect(() => {
    const available = new Set(machineList.map((machine) => machine.machineId))
    setSelectedMachineIds((current) => {
      const next = current.filter((id) => available.has(id))
      return next.length === current.length ? current : next
    })
  }, [machineList, setSelectedMachineIds])
  useEffect(() => {
    if (selectedCompany !== 'all' && !modelCompanies.some((c) => c.id === selectedCompany)) {
      setSelectedCompany('all')
    }
  }, [modelCompanies, selectedCompany, setSelectedCompany])
  useEffect(() => {
    if (selectedModel !== 'all' && !sessionModels.some((m) => m.id === selectedModel)) {
      setSelectedModel('all')
    }
  }, [sessionModels, selectedModel, setSelectedModel])
  useEffect(() => {
    if (selectedAccount !== 'all' && !sessionAccounts.some((a) => a.id === selectedAccount)) {
      setSelectedAccount('all')
    }
  }, [sessionAccounts, selectedAccount, setSelectedAccount])
  return { modelCompanies, sessionModels, sessionAccounts, workspaces, machineList, boardCards, toggleMachine }
}

function useFilterMetaCards(cards: OverviewCard[]): OverviewCard[] {
  return useHeldValue<OverviewCard[]>(
    (previous) => {
      if (previous === cards) return previous
      if (!previous || previous.length !== cards.length) return cards
      for (let i = 0; i < cards.length; i++) {
        if (!sameCardFilterMeta(previous[i]!, cards[i]!)) return cards
      }
      return previous
    },
    [cards],
  )
}
