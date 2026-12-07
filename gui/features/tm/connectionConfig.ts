// web and macOS use the synchronous local driver; iOS uses connectionConfig.native.ts.
export {
  STORAGE_TOKEN_KEY,
  STORAGE_URL_KEY,
  type ConnectionConfigDriver,
  type StoredConnection,
} from './connectionConfigShared'
export { connectionConfig } from './connectionConfigLocal'
