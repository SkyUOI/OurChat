const sessionKeys = ['token', 'userId', 'userOcid'] as const

export function readSession(key: (typeof sessionKeys)[number]) {
  return sessionStorage.getItem(key) ?? localStorage.getItem(key)
}

export function clearSession() {
  for (const key of sessionKeys) {
    sessionStorage.removeItem(key)
    localStorage.removeItem(key)
  }
}

export function saveSession(
  account: { token: string; id: bigint; ocid: string },
  remember: boolean,
) {
  clearSession()
  const storage = remember ? localStorage : sessionStorage
  storage.setItem('token', account.token)
  storage.setItem('userId', account.id.toString())
  storage.setItem('userOcid', account.ocid)
}
