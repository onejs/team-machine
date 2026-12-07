import { Stack } from 'one'
import { TabScene } from '~/interface/tm/mobile/TabScene.android'

// drilling into a task and switching tabs preserves the drilled-in state.
// each screen draws its own header.
export default function TasksLayout() {
  return (
    <TabScene>
      <Stack screenOptions={{ headerShown: false }}>
        <Stack.Screen name="index" />
        <Stack.Screen name="[taskId]" />
        <Stack.Screen name="commit/[sha]" />
        <Stack.Screen name="new" />
      </Stack>
    </TabScene>
  )
}
