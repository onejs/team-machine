import { iOS } from 'one/ios'
import { useAppTheme } from '~/interface/platform/useAppTheme'

export function ShareFolderLabel({ title }: { title: string }) {
  const { color11 } = useAppTheme()
  return (
    <iOS.Text
      text={title}
      style={{ width: '100%', height: 18 }}
      swiftStyle={{
        fontSize: 12,
        foregroundStyle: color11,
        lineLimitWithOptionalInt: 1,
        truncationMode: 'middle',
      }}
    />
  )
}
