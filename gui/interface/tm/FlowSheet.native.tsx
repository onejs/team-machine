import { iOS } from 'one/ios'
import type { FlowSheetProps } from './FlowSheet'
import { HarnessLogo } from './modelLogos'
import { NativeFormSheet } from './NativeFormSheet.native'

const Swift = iOS
export const CENTERED = { multilineTextAlignmentWithTextAlignment: 'center' } as const
export const FILL = {
  padding: 24,
  frameWithMinWidthAndIdealWidthAndMaxWidthAndMinHeightAndIdealHeightAndMaxHeightAndAlignment: {
    minWidth: null, idealWidth: null, maxWidth: Infinity, minHeight: null, idealHeight: null, maxHeight: Infinity, alignment: 'center',
  },
} as const

export function FlowSheet({ open, step, provider, onClose, title = '', confirm, children }: FlowSheetProps) {
  return (
    <NativeFormSheet
      open={open}
      title={step ? '' : title}
      grouped={!step}
      dismiss={step?.done ? 'done' : 'cancel'}
      closeLabel={step?.done ? 'Done' : 'Cancel'}
      confirm={!step && confirm ? { label: confirm.label, disabled: !confirm.run, onPress: () => confirm.run?.() } : undefined}
      onOpenChange={(next) => { if (!next) onClose() }}
    >
      {step ? (
        <Swift.VStack spacing={12} swiftStyle={FILL}>
          {provider ? (
            <Swift.Slot width={52} height={52}>
              <HarnessLogo harness={provider} size={52} color="label" />
            </Swift.Slot>
          ) : <Swift.Image systemName="macbook" swiftStyle={{ font: 'largeTitle' }} />}
          <Swift.Text text={step.title} swiftStyle={{ ...CENTERED, font: 'title2', fontWeight: 'semibold' }} />
          {step.detail ? <Swift.Text text={step.detail} swiftStyle={{ ...CENTERED, font: 'body', foregroundColor: 'secondary' }} /> : null}
          {step.busy ? <Swift.ProgressView /> : null}
          {step.action && !step.done ? (
            <Swift.Button label={step.action.label} swiftStyle={{ buttonStyle: 'bordered', controlSize: 'large' }} onPress={step.action.run} />
          ) : null}
        </Swift.VStack>
      ) : children}
    </NativeFormSheet>
  )
}
