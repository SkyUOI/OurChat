import { describe, it, expect, beforeEach, vi } from 'vitest'
import { mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import LoginView from '../LoginView.vue'
import ElementPlus from 'element-plus'
import { createI18n } from 'vue-i18n'

const mockAuth = vi.fn()
const mockGetServerInfo = vi.fn()

vi.mock('../../stores/grpc', () => ({
  useGrpcStore: () => ({
    authConn: {
      auth: mockAuth,
    },
    basicConn: {
      getServerInfo: mockGetServerInfo,
    },
  }),
}))

const mockPush = vi.fn()
vi.mock('vue-router', () => ({
  useRouter: () => ({
    push: mockPush,
  }),
}))

const localStorageMock = (() => {
  let store: Record<string, string> = {}
  return {
    getItem: vi.fn((key: string) => store[key] || null),
    setItem: vi.fn((key: string, value: string) => {
      store[key] = value
    }),
    removeItem: vi.fn((key: string) => {
      delete store[key]
    }),
    clear: vi.fn(() => {
      store = {}
    }),
  }
})()

Object.defineProperty(global, 'localStorage', {
  value: localStorageMock,
})

const i18n = createI18n({
  legacy: false,
  locale: 'en',
  messages: {
    en: {
      serverControlPanel: 'Server Control Panel',
      adminLogin: 'Admin Login',
      usernamePlaceholder: 'Username',
      passwordPlaceholder: 'Password',
      usernameRequired: 'Username is required',
      passwordRequired: 'Password is required',
      login: 'Login',
      rememberMe: 'Remember me',
      forgotPassword: 'Forgot password?',
      loginSuccess: 'Login successful',
      loginFailed: 'Login failed',
      connectionSuccess: 'Connection successful',
      connectionFailed: 'Connection failed',
    },
  },
})

describe('LoginView', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    localStorageMock.clear()
    sessionStorage.clear()
    vi.clearAllMocks()
    mockGetServerInfo.mockResolvedValue({})
    mockAuth.mockReset()
  })

  const mountComponent = () => {
    return mount(LoginView, {
      global: {
        plugins: [ElementPlus, i18n],
      },
    })
  }

  it('should render login form', async () => {
    const wrapper = mountComponent()
    await wrapper.vm.$nextTick()

    expect(wrapper.find('h2').text()).toContain('Server Control Panel')
    expect(wrapper.find('input[type="password"]').exists()).toBe(true)
    expect(wrapper.find('button[type="submit"]').exists()).toBe(true)
  })

  it('should call getServerInfo on mount', async () => {
    mockGetServerInfo.mockResolvedValue({})

    mountComponent()
    await new Promise((resolve) => setTimeout(resolve, 100))

    expect(mockGetServerInfo).toHaveBeenCalled()
  })

  it.each([
    { login: 'test@example.com', kind: 'email', remember: false },
    { login: 'test-ocid', kind: 'ocid', remember: true },
  ])('logs in with $kind and respects remember-me', async ({ login, kind, remember }) => {
    mockAuth.mockResolvedValue({
      response: {
        token: 'test-token',
        id: 1n,
        ocid: 'test-ocid',
      },
    })

    const wrapper = mountComponent()
    await wrapper.vm.$nextTick()

    await wrapper.get('input:not([type=password]):not([type=checkbox])').setValue(login)
    await wrapper.get('input[type=password]').setValue('password123')
    if (remember) await wrapper.find('input[type=checkbox]').setValue(true)

    await wrapper.find('form').trigger('submit.prevent')
    await new Promise((resolve) => setTimeout(resolve, 100))

    expect(mockAuth).toHaveBeenCalledWith(
      expect.objectContaining({ account: { oneofKind: kind, [kind]: login } }),
      {},
    )
    expect(localStorage.getItem('token')).toBe(remember ? 'test-token' : null)
    expect(sessionStorage.getItem('token')).toBe(remember ? null : 'test-token')
  })

  it('should not submit with empty fields', async () => {
    const wrapper = mountComponent()
    await wrapper.vm.$nextTick()

    await wrapper.find('form').trigger('submit.prevent')

    expect(mockAuth).not.toHaveBeenCalled()
  })
})
