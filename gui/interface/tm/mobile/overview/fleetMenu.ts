export const FLEET_PANELS = [
  { id: 'fleet-slots', title: 'Slots', systemImage: 'square.stack' },
  { id: 'fleet-workflows', title: 'Workflows', systemImage: 'flowchart' },
  { id: 'fleet-profiles', title: 'Profiles & Groups', systemImage: 'person.2' },
  { id: 'fleet-machines', title: 'Machines', systemImage: 'desktopcomputer' },
  { id: 'fleet-policies', title: 'Policies', systemImage: 'list.bullet.rectangle' },
] as const

export type FleetPanel = (typeof FLEET_PANELS)[number]['id']
