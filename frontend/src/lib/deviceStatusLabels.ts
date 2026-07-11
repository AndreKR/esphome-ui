import type { DeviceOnlineStatus } from '../types/api';

export function lanStatusLabel(status: DeviceOnlineStatus | undefined) {
  if (status === 'online') return 'Found in LAN';
  if (status === 'offline') return 'Not found in LAN';
  return 'Unknown';
}
