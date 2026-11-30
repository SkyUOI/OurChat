<template>
  <div class="logs-view">
    <div class="page-header">
      <h1 class="page-title">{{ $t('logsView') }}</h1>
      <p class="page-description">{{ $t('panelOperations.auditDescription') }}</p>
    </div>

    <el-card class="logs-card card-hover" shadow="hover">
      <div class="card-header">
        <h3>{{ $t('panelOperations.auditTitle') }}</h3>
        <div class="actions">
          <el-select
            v-model="action"
            clearable
            :placeholder="$t('panelOperations.auditAction')"
            style="width: 200px"
            @change="filterLogs"
          >
            <el-option
              v-for="key in actions"
              :key="key"
              :label="$t(`panelOperations.actions.${key}`)"
              :value="key"
            />
          </el-select>
          <el-button type="primary" :icon="Refresh" @click="refreshLogs" :loading="loading">
            {{ $t('refresh') }}
          </el-button>
        </div>
      </div>

      <el-alert
        v-if="error"
        :title="$t('panelOperations.auditError')"
        type="error"
        :closable="false"
        class="mb-4"
      />
      <el-table
        :data="logs"
        class="logs-table"
        stripe
        v-loading="loading"
        :empty-text="$t('panelOperations.auditEmpty')"
      >
        <el-table-column :label="$t('timestamp')" width="200">
          <template #default="{ row }">{{ formatTime(row) }}</template>
        </el-table-column>
        <el-table-column :label="$t('panelOperations.auditAction')">
          <template #default="{ row }">{{ $t(`panelOperations.actions.${row.action}`) }}</template>
        </el-table-column>
        <el-table-column :label="$t('panelOperations.actor')">
          <template #default="{ row }">{{ row.actorId.toString() }}</template>
        </el-table-column>
        <el-table-column :label="$t('panelOperations.target')">
          <template #default="{ row }">{{ row.targetId?.toString() ?? '—' }}</template>
        </el-table-column>
      </el-table>

      <div class="pagination-container">
        <el-pagination
          v-model:current-page="pagination.page"
          v-model:page-size="pagination.pageSize"
          :page-sizes="[20, 50, 100]"
          :total="totalLogs"
          layout="sizes, prev, pager, next, total"
          @size-change="handleSizeChange"
          @current-change="handlePageChange"
        />
      </div>
    </el-card>
  </div>
</template>

<script setup lang="ts">
import { ref, reactive, onMounted } from 'vue'
import { Refresh } from '@element-plus/icons-vue'
import type { AuditEvent } from '@/api/service/server_manage/operations/v1/operations'
import { Timestamp } from '@/api/google/protobuf/timestamp'
import { useGrpcStore } from '@/stores/grpc'

const grpc = useGrpcStore()
const loading = ref(false)
const error = ref(false)
const action = ref('')
const actions = [
  'banUser',
  'unbanUser',
  'deleteAccount',
  'assignRole',
  'removeRole',
  'publishAnnouncement',
  'setConfig',
  'setServerStatus',
  'deleteSession',
  'removeSessionMember',
]
const logs = ref<AuditEvent[]>([])
const pagination = reactive({ page: 1, pageSize: 20 })
const totalLogs = ref(0)
let latestRequest = 0

function formatTime(event: AuditEvent) {
  return event.occurredAt ? Timestamp.toDate(event.occurredAt).toLocaleString() : '—'
}

async function refreshLogs() {
  const request = ++latestRequest
  loading.value = true
  error.value = false
  try {
    const { response } = await grpc.serverManageConn.listAuditEvents({
      page: pagination.page,
      pageSize: pagination.pageSize,
      action: action.value || undefined,
    })
    if (request !== latestRequest) return
    logs.value = response.events
    totalLogs.value = response.totalCount
  } catch {
    if (request !== latestRequest) return
    logs.value = []
    error.value = true
  } finally {
    if (request === latestRequest) loading.value = false
  }
}

function filterLogs() {
  pagination.page = 1
  void refreshLogs()
}

function handleSizeChange(size: number) {
  pagination.pageSize = size
  filterLogs()
}

function handlePageChange(page: number) {
  pagination.page = page
  void refreshLogs()
}

onMounted(refreshLogs)
</script>

<style scoped>
.logs-view {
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

.logs-card {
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

.actions {
  display: flex;
  gap: 12px;
}

.logs-table {
  border-radius: 12px;
  overflow: hidden;
  margin-bottom: 20px;
}

.pagination-container {
  display: flex;
  justify-content: flex-end;
}
</style>
