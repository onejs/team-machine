import { createContext } from 'react'

// the tab bar's height over a page, which its floating controls rest above.
export const ShellBottomInset = createContext(0)

// whether the shell shows the chats tab. only the leaves that react to it read
// it, so a tab switch re-renders them and not the overview.
export const ChatsTabActive = createContext(true)
