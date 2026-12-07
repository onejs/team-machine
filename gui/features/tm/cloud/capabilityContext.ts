import { sha256 } from "@noble/hashes/sha2.js";

import { encodeBase64URL, encodeProtocolContext } from "../encryption/encoding";
import type { CapabilityGrantV1, CapabilityProofV1 } from "./capabilityGrant";

// Per-request stream binding, specified in plans/direct-data-plane-wire.md §1.
//
// THE ATTACK THIS EXISTS FOR. Stream keys derive from the grant plus a stream
// id. An earlier design used one stream id per grant ("<grant_id>.response"),
// so every concurrent request under one grant shared a single key. Only the
// base nonce differed, and the base nonce travels in the descriptor, which the
// relay carries. A relay could therefore take response B, descriptor and frames
// together, and return it as the answer to request A: same key, B's nonce from
// B's own descriptor, clean decrypt, wrong answer believed. Ask for a diff,
// receive a source file, trust it.
//
// Neither response is forged. Two legitimately authorized responses are simply
// swapped, which is why nothing in the authorization path catches it.
//
// Binding the stream id to the specific PROOF closes it: a response from
// request A cannot decrypt in request B even when neither descriptor has been
// seen before, because the keys differ.

export type CapabilityCarrier = "http" | "ws:agentbus.v1";

/**
 * Derives the request context both ends compute locally.
 *
 * It is never read from a descriptor. A relay-supplied value would defeat the
 * whole point, since the relay is what we are binding against.
 */
export function requestContextV1(options: {
  readonly grant: CapabilityGrantV1;
  readonly proof: CapabilityProofV1;
  readonly carrier: CapabilityCarrier;
}): string {
  const { grant, proof, carrier } = options;
  return encodeBase64URL(
    sha256(
      encodeProtocolContext("agentbus-capability-request-context-v1", [
        // the grant MAC is the complete grant identity, and the proof HMAC is
        // unique per request: together they cannot repeat across two requests.
        grant.mac,
        proof.proof,
        carrier,
        proof.method,
        proof.path,
        proof.query,
        // content type and body length belong here too: without them, changing
        // only proof.content_type left the context unchanged, so two requests
        // differing only in content type shared a stream key.
        proof.content_type,
        proof.body_length,
        proof.body_hash,
        proof.issued_at_ms,
        proof.nonce,
      ]),
    ),
  );
}

/** Stream ids are purpose-tagged so an HTTP response cannot reach a socket parser. */
export function responseStreamID(context: string): string {
  return `http-response:${context}`;
}

export function socketDownStreamID(context: string): string {
  return `socket-m2d:${context}`;
}

export function socketUpStreamID(context: string): string {
  return `socket-d2m:${context}`;
}
