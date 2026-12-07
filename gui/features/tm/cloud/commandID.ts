let cloudCommandSequence = 0;

export function nextCloudCommandID(scope: string, kind: string): string {
  cloudCommandSequence += 1;
  return `mobile:${kind}:${scope}:${Date.now()}:${cloudCommandSequence}`;
}
