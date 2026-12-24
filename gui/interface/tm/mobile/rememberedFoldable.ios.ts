import { UserDefaults } from 'one/ios/Foundation'

const KEY = 'TM_FOLDABLE'

// the hinge answers about a second into a launch, after the first layout has
// chosen its bars. a device never starts or stops folding, so the last answer stands.
export const rememberedFoldable = () => UserDefaults.standard.bool(KEY)
export const rememberFoldable = (foldable: boolean) => void UserDefaults.standard.setForKey(foldable, KEY)
