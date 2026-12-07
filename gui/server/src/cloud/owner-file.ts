import { constants } from 'node:fs'
import { chmod, link, mkdir, open, readFile, rename, stat, unlink } from 'node:fs/promises'
import { dirname } from 'node:path'

export async function assertOwnerOnly(path: string) {
  const metadata = await stat(path)
  if (!metadata.isFile() || (metadata.mode & 0o077) !== 0) {
    throw new Error(`${path} must be an owner-only regular file`)
  }
  const parent = dirname(path)
  const parentMetadata = await stat(parent)
  if (!parentMetadata.isDirectory() || (parentMetadata.mode & 0o077) !== 0) {
    throw new Error(`${parent} must be an owner-only directory`)
  }
}

export async function writeOwnerOnlyJSON(path: string, value: unknown) {
  const parent = dirname(path)
  await mkdir(parent, { recursive: true, mode: 0o700 })
  await chmod(parent, 0o700)
  const temporary = `${path}.${process.pid}.${crypto.randomUUID()}.tmp`
  try {
    const file = await open(
      temporary,
      constants.O_CREAT | constants.O_EXCL | constants.O_WRONLY,
      0o600,
    )
    try {
      await file.writeFile(`${JSON.stringify(value)}\n`, 'utf8')
      await file.sync()
    } finally {
      await file.close()
    }
    await rename(temporary, path)
  } catch (error) {
    await unlink(temporary).catch(() => {})
    throw error
  }
  const directory = await open(parent, constants.O_RDONLY)
  try {
    await directory.sync()
  } finally {
    await directory.close()
  }
}

export async function loadOrCreateOwnerOnlySecret(
  path: string,
  length: number,
  randomBytes: (length: number) => Uint8Array,
) {
  if (!Number.isSafeInteger(length) || length < 1) throw new Error('invalid secret length')
  const read = async () => {
    await assertOwnerOnly(path)
    const encoded = (await readFile(path, 'utf8')).trim()
    if (!/^[A-Za-z0-9_-]+$/.test(encoded)) throw new Error(`invalid owner-only secret ${path}`)
    const secret = Buffer.from(encoded, 'base64url')
    if (secret.byteLength !== length || secret.toString('base64url') !== encoded) {
      throw new Error(`invalid owner-only secret ${path}`)
    }
    return new Uint8Array(secret)
  }
  try {
    return await read()
  } catch (error) {
    if (!isMissingFile(error)) throw error
  }

  const secret = randomBytes(length)
  if (secret.byteLength !== length) throw new Error('secure random source returned the wrong length')
  const parent = dirname(path)
  await mkdir(parent, { recursive: true, mode: 0o700 })
  await chmod(parent, 0o700)
  const temporary = `${path}.${process.pid}.${crypto.randomUUID()}.tmp`
  const file = await open(
    temporary,
    constants.O_CREAT | constants.O_EXCL | constants.O_WRONLY,
    0o600,
  )
  try {
    await file.writeFile(`${Buffer.from(secret).toString('base64url')}\n`, 'utf8')
    await file.sync()
  } finally {
    await file.close()
  }
  try {
    await link(temporary, path)
  } catch (error) {
    if (!isAlreadyExists(error)) throw error
    return await read()
  } finally {
    await unlink(temporary).catch(() => {})
  }
  const directory = await open(parent, constants.O_RDONLY)
  try {
    await directory.sync()
  } finally {
    await directory.close()
  }
  return secret.slice()
}

function isMissingFile(error: unknown) {
  return typeof error === 'object' && error !== null && 'code' in error && error.code === 'ENOENT'
}

function isAlreadyExists(error: unknown) {
  return typeof error === 'object' && error !== null && 'code' in error && error.code === 'EEXIST'
}
