// Legacy import path kept for third-party plugins; use musegramInfoHelper in new code.
// Explicit re-exports only: export * breaks under the virtualized CJS loader
// (__reExport is not defined), so list every symbol by name.
export {
  APP_NAME,
  readVersion,
  readDisplayVersion,
  readAppName,
  readDeviceParams,
  userAgent,
} from "./musegramInfoHelper";
