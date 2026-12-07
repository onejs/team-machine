import { Android } from 'one/android'
import { useImperativeHandle, useRef, type ComponentRef } from 'react'
import { miniWebViewPageStyle, type MiniWebViewPageProps } from './miniWebViewPageContract'

export function MiniWebViewPage({ ref, url, inset, ...props }: MiniWebViewPageProps) {
  const webViewRef = useRef<ComponentRef<typeof Android.WebView>>(null)
  useImperativeHandle(ref, () => ({
    goBack: () => webViewRef.current?.goBack(),
    goForward: () => webViewRef.current?.goForward(),
    reload: () => webViewRef.current?.reload(),
  }), [])
  return (
    <Android.WebView
      {...props}
      ref={webViewRef}
      source={{ uri: url }}
      style={{
        ...miniWebViewPageStyle,
        marginTop: inset.top,
        marginRight: inset.right,
        marginBottom: inset.bottom,
        marginLeft: inset.left,
      }}
    />
  )
}
