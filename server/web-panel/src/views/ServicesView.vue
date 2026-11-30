<template>
  <div class="services-view">
    <div class="page-header">
      <h1 class="page-title">{{ $t('servicesManagement') }}</h1>
      <p class="page-description">{{ $t('servicesManagementDescription') }}</p>
    </div>

    <el-card class="services-card card-hover" shadow="hover">
      <div class="card-header">
        <h3>{{ $t('serviceStatus') }}</h3>
        <el-button type="primary" :icon="Refresh" @click="refreshServices" :loading="loading">
          {{ $t('refresh') }}
        </el-button>
      </div>

      <el-alert v-if="error" :title="error" type="error" :closable="false" class="mb-4" />
      <el-table :data="services" stripe v-loading="loading">
        <el-table-column prop="name" :label="$t('serviceName')" />
        <el-table-column :label="$t('status')" width="180">
          <template #default="{ row }">
            <el-tag
              :type="
                row.state === 'healthy'
                  ? 'success'
                  : row.state === 'maintenance'
                    ? 'warning'
                    : 'danger'
              "
            >
              {{ $t(`panelOperations.health.${row.state}`) }}
            </el-tag>
          </template>
        </el-table-column>
      </el-table>
      <el-button v-if="status && !error" class="mt-4" :loading="saving" @click="toggleMaintenance">
        {{
          $t(
            status.maintaining
              ? 'panelOperations.exitMaintenance'
              : 'panelOperations.enterMaintenance',
          )
        }}
      </el-button>
    </el-card>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { Refresh } from '@element-plus/icons-vue'
import { ElMessageBox } from 'element-plus'
import { useI18n } from 'vue-i18n'
import { ServerStatus } from '@/api/service/server_manage/set_server_status/v1/set_server_status'
import type { GetPanelStatusResponse } from '@/api/service/server_manage/operations/v1/operations'
import { useGrpcStore } from '@/stores/grpc'

const { t } = useI18n()
const grpc = useGrpcStore()
const loading = ref(false)
const saving = ref(false)
const error = ref('')
const status = ref<GetPanelStatusResponse>()
const services = computed(() => {
  const value = status.value
  if (!value) return []
  return [
    { name: 'OurChat', state: value.maintaining ? 'maintenance' : 'healthy' },
    { name: 'PostgreSQL', state: value.postgresqlHealthy ? 'healthy' : 'unavailable' },
    { name: 'Redis', state: value.redisHealthy ? 'healthy' : 'unavailable' },
    { name: 'RabbitMQ', state: value.rabbitmqHealthy ? 'healthy' : 'unavailable' },
  ]
})

async function refreshServices() {
  if (loading.value) return
  loading.value = true
  error.value = ''
  try {
    status.value = (await grpc.serverManageConn.getPanelStatus({})).response
  } catch {
    status.value = undefined
    error.value = t('panelOperations.statusError')
  } finally {
    loading.value = false
  }
}

async function toggleMaintenance() {
  if (!status.value || saving.value) return
  const maintaining = status.value.maintaining
  try {
    await ElMessageBox.confirm(
      t(maintaining ? 'panelOperations.confirmExit' : 'panelOperations.confirmEnter'),
      t('serviceStatus'),
      { type: 'warning' },
    )
  } catch {
    return
  }

  saving.value = true
  try {
    await grpc.serverManageConn.setServerStatus({
      serverStatus: maintaining ? ServerStatus.NORMAL : ServerStatus.MAINTAINING,
      reason: '',
    })
    await refreshServices()
  } catch {
    error.value = t('panelOperations.changeError')
  } finally {
    saving.value = false
  }
}

onMounted(refreshServices)
</script>

<style scoped>
.services-view {
  animation: fadeInUp 0.4s ease-out;
}

.page-header {
  margin-bottom: 24px;
}

.page-title {
  font-size: 28px;
  font-weight: 700;
  color: #1e293b;
  margin-bottom: 8px;
}

.page-description {
  font-size: 14px;
  color: #64748b;
}

.services-card {
  border-radius: 16px;
  border: 1px solid #e2e8f0;
  overflow: hidden;
}

.card-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  margin-bottom: 20px;
}

.card-header h3 {
  font-size: 18px;
  font-weight: 600;
  color: #334155;
  margin: 0;
}

.service-table {
  border-radius: 12px;
  overflow: hidden;
}
</style>
