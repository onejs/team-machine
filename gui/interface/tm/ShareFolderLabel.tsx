import { style } from 'one'
import { singleLine, textSize } from '~/interface/layout'

const fileName = style(textSize[1], singleLine, { color: 'var(--color11)', textAlign: 'center' })

export function ShareFolderLabel({ title }: { title: string }) {
  return <span {...fileName}>{title}</span>
}
