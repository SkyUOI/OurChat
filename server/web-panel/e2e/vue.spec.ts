import { test, expect } from '@playwright/test'

// The app is served under the /panel base path, so all navigations must
// stay inside it (the dev/preview server rejects bare non-base URLs).
test('visits the app root url redirects to login when not authenticated', async ({
  page,
}) => {
  await page.goto('/panel')

  await expect(page).toHaveURL(/.*login/)
  await expect(page.locator('.login-card h2')).toContainText('Server Control Panel')
})
