import { createContext } from 'react'

export const ChatsStartup = createContext<'deferred' | 'warming' | 'ready'>('ready')
