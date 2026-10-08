import { test, expect } from '@playwright/test'

// The app is served under the /panel base path, so all navigations must
// stay inside it (the dev/preview server rejects bare non-base URLs).
test.describe('Authentication', () => {
  test('protected route redirects to login without token', async ({ page }) => {
    await page.goto('/panel/dashboard')
    await expect(page).toHaveURL(/.*login/)

    await page.goto('/panel/monitor')
    await expect(page).toHaveURL(/.*login/)

    await page.goto('/panel/users')
    await expect(page).toHaveURL(/.*login/)
  })

  test('can access protected routes with valid token', async ({ page }) => {
    // Load the app origin first so localStorage is written where the
    // router guard can read it, not on the blank page's opaque origin.
    await page.goto('/panel/login')

    await page.addScriptTag({
      content: `localStorage.setItem('token', 'fake-test-token');`,
    })

    await page.goto('/panel')
    await expect(page).not.toHaveURL(/.*login/)
  })

  test('login page renders correctly', async ({ page }) => {
    await page.goto('/panel/login')

    await expect(page.locator('.login-card h2')).toContainText('Server Control Panel')
    await expect(
      page.locator('.login-card input:not([type="checkbox"])'),
    ).toHaveCount(2)
    await expect(page.locator('.login-card button[type="submit"]')).toBeVisible()
  })
})
