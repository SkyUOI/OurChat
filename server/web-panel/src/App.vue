<script setup lang="ts">
import { ref } from 'vue'
import { RouterView, useRoute } from 'vue-router'
import Header from '@/components/Header.vue'
import Sidebar from '@/components/Sidebar.vue'

const route = useRoute()
const sidebarCollapsed = ref(false)
</script>

<template>
  <div class="app-container">
    <Sidebar v-if="route.name && route.name !== 'Login'" :class="{ collapsed: sidebarCollapsed }" />
    <div class="main-container">
      <Header
        v-if="route.name && route.name !== 'Login'"
        :sidebar-collapsed="sidebarCollapsed"
        @toggle-sidebar="sidebarCollapsed = $event"
      />
      <div class="content" :class="{ 'login-content': route.name === 'Login' }">
        <router-view v-slot="{ Component }">
          <transition name="page" mode="out-in">
            <component :is="Component" />
          </transition>
        </router-view>
      </div>
    </div>
  </div>
</template>

<style scoped>
.app-container {
  display: flex;
  height: 100vh;
  background: linear-gradient(135deg, #f8fafc 0%, #f1f5f9 50%, #e2e8f0 100%);
}

.main-container {
  flex: 1;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.content {
  padding: 24px;
  overflow-y: auto;
  flex: 1;
}
.login-content {
  padding: 0;
}

@media (max-width: 760px) {
  .app-container {
    flex-direction: column;
  }

  .content {
    padding: 12px;
  }

  .login-content {
    padding: 0;
  }
}
</style>
