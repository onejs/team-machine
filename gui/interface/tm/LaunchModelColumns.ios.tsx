import { One, systemColor } from 'one'
import { iOS } from 'one/ios'
import { HarnessTile } from './modelLogos'

const Swift = iOS

export type LaunchModelColumnsProps = {
  providers: { id: string; label: string; disabled?: boolean }[]
  selectedProviderId: string
  onSelectProvider: (providerId: string) => void
  models: { id: string; label: string }[]
  selectedModelId?: string
  onSelectModel: (modelId: string | undefined) => void
  efforts?: { id: string; label: string }[]
  selectedEffortId?: string
  onSelectEffort?: (effortId: string | undefined) => void
  accounts?: { id: string; label: string; disabled?: boolean }[]
  selectedAccountId?: string
  onSelectAccount?: (accountId: string) => void
}

const PILL_ACTIVE_BG = 'rgba(120, 120, 128, 0.2)'
const ROW_HEIGHT = 36
const TILE = 40
const CELL_PAD = 10
// rows scroll edge to edge; the inset lives inside the scroller, on the form's leading edge
const EDGE_INSET = 15

// every pill is plain rounded text; selection is the only colour
function Pill({ label, active, disabled, onPress }: {
  label: string
  active: boolean
  disabled?: boolean
  onPress: () => void
}) {
  return (
    <Swift.Button
      onPress={() => {
        if (disabled) return
        void One.Haptics.selection()
        onPress()
      }}
      swiftStyle={{ buttonStyle: 'plain', disabled, opacity: disabled ? 0.45 : 1 }}
    >
      <Swift.HStack
        alignment="center"
        swiftStyle={{
          paddingLeading: 12,
          paddingTrailing: 12,
          paddingTop: 8,
          paddingBottom: 8,
          background: active ? PILL_ACTIVE_BG : undefined,
          cornerRadius: 9,
        }}
      >
        <Swift.Text
          text={label}
          swiftStyle={{
            fontSize: 14,
            fontDesign: 'rounded',
            foregroundStyle: systemColor.label,
            lineLimitWithOptionalInt: 1,
          }}
        />
      </Swift.HStack>
    </Swift.Button>
  )
}

// a provider is its mark first, as on a home screen: the tile carries the brand, the
// name sits small underneath, and selection is a fill behind both
function ProviderCell({ id, label, active, disabled, onPress }: {
  id: string
  label: string
  active: boolean
  disabled?: boolean
  onPress: () => void
}) {
  return (
    <Swift.Button
      onPress={() => {
        if (disabled) return
        void One.Haptics.selection()
        onPress()
      }}
      swiftStyle={{ buttonStyle: 'plain', disabled, opacity: disabled ? 0.45 : 1 }}
    >
      <Swift.VStack
        alignment="center"
        spacing={5}
        swiftStyle={{
          paddingLeading: CELL_PAD,
          paddingTrailing: CELL_PAD,
          paddingTop: 7,
          paddingBottom: 6,
          background: active ? PILL_ACTIVE_BG : undefined,
          cornerRadius: 14,
        }}
      >
        <Swift.Slot width={TILE} height={TILE}>
          <HarnessTile harness={id} size={TILE} />
        </Swift.Slot>
        <Swift.Text
          text={label}
          swiftStyle={{
            fontSize: 12,
            foregroundStyle: active ? systemColor.label : systemColor.secondaryLabel,
            lineLimitWithOptionalInt: 1,
          }}
        />
      </Swift.VStack>
    </Swift.Button>
  )
}

function PillRow({ children, height = ROW_HEIGHT, inset = EDGE_INSET, spacing = 6 }: {
  children: React.ReactNode
  height?: number
  inset?: number
  spacing?: number
}) {
  return (
    <Swift.ScrollView
      axes="horizontal"
      showsIndicators={false}
      swiftStyle={{ frameWithWidthAndHeightAndAlignment: { width: null, height, alignment: 'leading' } }}
    >
      <Swift.HStack alignment="center" spacing={spacing} swiftStyle={{ paddingLeading: inset, paddingTrailing: inset }}>{children}</Swift.HStack>
    </Swift.ScrollView>
  )
}

// provider, model, effort and account each take their own row of pills
export function LaunchModelColumns({
  providers,
  selectedProviderId,
  onSelectProvider,
  models,
  selectedModelId,
  onSelectModel,
  efforts = [],
  selectedEffortId,
  onSelectEffort,
  accounts = [],
  selectedAccountId,
  onSelectAccount,
}: LaunchModelColumnsProps) {
  return (
    <Swift.VStack alignment="leading" spacing={6} swiftStyle={{ listRowInsets: { edges: 'all', length: 0 }, paddingTop: 6, paddingBottom: 6 }}>
      {/* the tile, not its selection fill, sits on the form's leading edge */}
      <PillRow height={TILE + 34} inset={EDGE_INSET - CELL_PAD} spacing={2}>
        {providers.map((provider) => (
          <ProviderCell
            key={provider.id}
            id={provider.id}
            label={provider.label}
            active={provider.id === selectedProviderId}
            disabled={provider.disabled}
            onPress={() => onSelectProvider(provider.id)}
          />
        ))}
      </PillRow>
      {models.length ? (
        <PillRow>
          {models.map((model) => (
            <Pill
              key={model.id || 'default'}
              label={model.label}
              active={(selectedModelId ?? '') === model.id}
              onPress={() => onSelectModel(model.id || undefined)}
            />
          ))}
        </PillRow>
      ) : null}
      {efforts.length > 1 ? (
        <PillRow>
          {efforts.map((effort) => (
            <Pill
              key={effort.id}
              label={effort.label}
              active={effort.id === (selectedEffortId ?? efforts[0]?.id)}
              onPress={() => onSelectEffort?.(effort.id || undefined)}
            />
          ))}
        </PillRow>
      ) : null}
      {accounts.length > 1 ? (
        <PillRow>
          {accounts.map((account) => (
            <Pill
              key={account.id}
              label={account.label}
              active={account.id === selectedAccountId}
              disabled={account.disabled}
              onPress={() => onSelectAccount?.(account.id)}
            />
          ))}
        </PillRow>
      ) : null}
    </Swift.VStack>
  )
}
