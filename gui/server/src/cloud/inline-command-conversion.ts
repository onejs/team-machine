import {
  commandBodyReference,
  type createCloudCommandBodies,
} from '../../../features/tm/cloud/commandBodies'
import {
  parseCloudCommandEnvelope,
  type CloudCommandAcknowledgementV1,
  type CloudCommandEnvelopeV1,
  type CloudCommandReferenceV1,
} from '../../../features/tm/cloud/controlProtocol'

// rows admitted before the R2 cutover still hold their sealed envelope inline.
// this converts each one to a reference exactly once, then hands the existing
// envelope to the processor. an invalid envelope is acknowledged as failed so
// the serial subscription reaches the rows behind it; storage failures retry.
export function createInlineCommandConversion(options: {
  readonly bodies: Pick<ReturnType<typeof createCloudCommandBodies>, 'loadCommand'>
  convert(reference: CloudCommandReferenceV1): Promise<void>
  acknowledge(acknowledgement: CloudCommandAcknowledgementV1): Promise<void>
}) {
  return {
    // resolves undefined when the row was terminally acknowledged instead.
    async load(value: unknown, deadlineAtMs?: number): Promise<CloudCommandEnvelopeV1 | undefined> {
      if (typeof value !== 'object' || value === null || !('ciphertext' in value)) {
        return options.bodies.loadCommand(value as CloudCommandReferenceV1, deadlineAtMs)
      }
      const failed = (commandID: unknown, error: unknown) =>
        options.acknowledge({
          version: 1,
          command_id: String(commandID),
          status: 'failed',
          error: `inline cloud command could not be converted to an R2 reference: ${
            error instanceof Error ? error.message : String(error)
          }`.slice(0, 512),
        })
      let envelope: CloudCommandEnvelopeV1
      try {
        envelope = parseCloudCommandEnvelope(value)
      } catch (error) {
        await failed((value as { command_id?: unknown }).command_id, error)
        return undefined
      }
      // the owning mutator stores the admitted row; generic uploads remain requester scoped.
      await options.convert(commandBodyReference(envelope))
      return envelope
    },
  }
}
