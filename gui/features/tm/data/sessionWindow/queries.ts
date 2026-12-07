import { zql } from '../queryBuilder'

export const sessionWindow = (props: { ids: string[] }) =>
  zql.session.where('id', 'IN', props.ids)
