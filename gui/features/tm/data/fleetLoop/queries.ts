import { zql } from '../queryBuilder'

export const fleetLoops = () => zql.fleet_loop.orderBy('title', 'asc')
