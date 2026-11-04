use crate::jvm::traits::JvmStore;
use crate::jvm::types::*;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// 纯内存实现的 JVM 存储（用于测试与临时缓存）
#[derive(Debug, Default, Clone)]
pub struct InMemoryJvmStore {
    inner: Arc<RwLock<HashMap<String, JvmRuntime>>>,
}

impl InMemoryJvmStore {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

#[async_trait]
impl JvmStore for InMemoryJvmStore {
    async fn list_all(&self) -> Result<Vec<JvmRuntime>, JvmError> {
        let lock = self.inner.read().await;
        Ok(lock.values().cloned().collect())
    }

    async fn get_by_id(&self, id: &str) -> Result<Option<JvmRuntime>, JvmError> {
        let lock = self.inner.read().await;
        Ok(lock.get(id).cloned())
    }

    async fn save(&self, jvm: &JvmRuntime) -> Result<(), JvmError> {
        let mut lock = self.inner.write().await;
        lock.insert(jvm.id.clone(), jvm.clone());
        Ok(())
    }

    async fn remove(&self, id: &str) -> Result<bool, JvmError> {
        let mut lock = self.inner.write().await;
        Ok(lock.remove(id).is_some())
    }
}
