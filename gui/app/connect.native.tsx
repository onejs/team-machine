import { useFocusEffect, useRouter } from 'one'

export const restore = false

export default function ConnectRoute() {
  const router = useRouter()

  useFocusEffect(() => {
    // pairing consumes the original url in NativeConnectionLinkGate.
    if (router.canGoBack()) router.back()
    else void router.replace('/')
  })

  return null
}
