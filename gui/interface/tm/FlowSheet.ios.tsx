import { iOS } from 'one/ios'
import type { FlowSheetProps } from './FlowSheet'
import { HarnessLogo } from './modelLogos'
import { NativeFormSheet } from './NativeFormSheet.ios'

const Swift = iOS
const CENTERED = { multilineTextAlignmentWithTextAlignment: 'center' } as const
const FILL = {
  padding: 24,
  frameWithMinWidthAndIdealWidthAndMaxWidthAndMinHeightAndIdealHeightAndMaxHeightAndAlignment: {
    minWidth: null, idealWidth: null, maxWidth: Infinity, minHeight: null, idealHeight: null, maxHeight: Infinity, alignment: 'center',
  },
} as const

export function FlowSheet({ open, step, provider, onClose, title = '', children }: FlowSheetProps) {
  return (
    <NativeFormSheet
      open={open}
      title={step ? '' : title}
      dismiss={step?.done ? 'done' : 'cancel'}
      closeLabel={step?.done ? 'Done' : 'Cancel'}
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
