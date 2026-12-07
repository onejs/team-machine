// the machine detail's Sessions row asks the chats list to show one machine;
// the list may mount after the request, so the last ask waits for it.
let selectMachine: ((machineId: string) => void) | undefined
let pendingMachine: string | undefined

export function requestMachineChats(machineId: string) {
  if (selectMachine) selectMachine(machineId)
  else pendingMachine = machineId
}

export function registerMachineChatFilter(select: (machineId: string) => void) {
  selectMachine = select
  if (pendingMachine) {
    select(pendingMachine)
    pendingMachine = undefined
  }
  return () => {
    if (selectMachine === select) selectMachine = undefined
  }
}
