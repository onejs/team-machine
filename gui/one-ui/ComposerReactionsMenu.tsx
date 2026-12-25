import { One } from 'one'
import { ComposerActionMenu } from './ComposerActionMenu'
import type { MenuAction } from '~/interface/tm/menuActions'
import {
  COMPOSER_REACTION_ACTIONS,
  type ComposerReactionsMenuProps,
} from '~/interface/tm/composerReactions'

export function ComposerReactionsMenu({
  reactions,
  color,
  width,
  height,
}: ComposerReactionsMenuProps) {
  const items: MenuAction[] = COMPOSER_REACTION_ACTIONS.map(({ id, title, symbol, handler }) => {
    const run = reactions[handler]
    return {
      id,
      title,
      icon: symbol,
      disabled: !run,
      onSelect: () => {
        if (!run) return
        void One.Haptics.impact('soft')
        run()
      },
    }
  })
  return (
    <ComposerActionMenu
      actions={items.reverse()}
      label="Reactions"
      testID="mobile-composer-reactions"
    >
      <button
        type="button"
        style={{
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'center',
          width,
          height,
          padding: 0,
          border: 0,
          background: 'transparent',
        }}
      >
        <ReactionsIcon color={color} />
      </button>
    </ComposerActionMenu>
  )
}

export function ReactionsIcon({ color }: { color: string }) {
  return (
    <svg
      aria-hidden="true"
      width={18}
      height={18}
      viewBox="0 0 24 24"
      fill="none"
      stroke={color}
      strokeWidth={2}
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d="M22 11v1a10 10 0 1 1-9-10" />
      <path d="M8 14s1.5 2 4 2 4-2 4-2" />
      <line x1={9} x2={9.01} y1={9} y2={9} />
      <line x1={15} x2={15.01} y1={9} y2={9} />
      <path d="M16 5h6M19 2v6" />
    </svg>
  )
}
