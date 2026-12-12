use crate::planner::{ApprovedPlan, ApprovedRequirements, DraftPlan, Requirements, digest};

use super::{Error, Store, unix_ms};

impl Store {
    pub async fn approve_requirements(&self, requirements: &Requirements) -> Result<String, Error> {
        requirements.validate(None)?;
        let hash = digest(requirements)?;
        self.save_approval("requirements", &hash, false).await?;
        Ok(hash)
    }

    pub async fn authorize_requirements(
        &self,
        requirements: Requirements,
    ) -> Result<ApprovedRequirements, Error> {
        self.require_approved_requirements(&requirements).await?;
        Ok(ApprovedRequirements(requirements))
    }

    async fn require_approved_requirements(
        &self,
        requirements: &Requirements,
    ) -> Result<(), Error> {
        requirements.validate(None)?;
        if !self
            .has_approval("requirements", &digest(requirements)?, false)
            .await?
        {
            return Err(Error::RequirementsUnapproved);
        }
        Ok(())
    }

    pub async fn approve_plan(
        &self,
        plan: &DraftPlan,
        fetch_dependencies: bool,
    ) -> Result<String, Error> {
        plan.validate()?;
        self.require_approved_requirements(&plan.requirements)
            .await?;
        let hash = digest(plan)?;
        self.save_approval("plan", &hash, fetch_dependencies)
            .await?;
        Ok(hash)
    }

    pub async fn authorize_plan(
        &self,
        plan: DraftPlan,
        fetch_dependencies: bool,
    ) -> Result<ApprovedPlan, Error> {
        plan.validate()?;
        self.require_approved_requirements(&plan.requirements)
            .await?;
        let sha256 = digest(&plan)?;
        if !self
            .has_approval("plan", &sha256, fetch_dependencies)
            .await?
        {
            return Err(Error::PlanUnapproved);
        }
        Ok(ApprovedPlan {
            draft: plan,
            fetch_dependencies,
            sha256,
        })
    }

    async fn save_approval(&self, kind: &str, hash: &str, fetch: bool) -> Result<(), Error> {
        sqlx::query("INSERT INTO planner_approvals (kind, digest, fetch_dependencies, approved_at_ms) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING")
            .bind(kind).bind(hash).bind(fetch).bind(unix_ms()).execute(&self.pool).await?;
        Ok(())
    }

    async fn has_approval(&self, kind: &str, hash: &str, fetch: bool) -> Result<bool, Error> {
        Ok(sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM planner_approvals WHERE kind = ? AND digest = ? AND fetch_dependencies = ?)")
            .bind(kind).bind(hash).bind(fetch).fetch_one(&self.pool).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    #[tokio::test]
    async fn migrates_existing_run_history_before_recording_approvals() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("proof");
        super::super::private_directory(&path).unwrap();
        let options = SqliteConnectOptions::new()
            .filename(path.join("history.sqlite3"))
            .create_if_missing(true);
        let old = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("001.sql"))
            .execute(&old)
            .await
            .unwrap();
        sqlx::raw_sql("INSERT INTO projects VALUES (1, 'previous project'); INSERT INTO tasks VALUES (1, 1, 'fixtures', 'hash'); INSERT INTO runs (id, task_id, started_at_ms, runtime_identity, metadata_json) VALUES (1, 1, 0, 'fixtures-v1', '{}');")
            .execute(&old).await.unwrap();
        old.close().await;

        let store = Store::open(&path, &[]).await.unwrap();
        let history = store.history(1).await.unwrap();
        assert_eq!(history[0]["project"], "previous project");
        let requirements = serde_json::from_value(serde_json::json!({"criteria":[{
            "id":"R1", "statement":"Build succeeds", "source_text":"Build succeeds", "required":true, "ambiguity":null
        }]})).unwrap();
        store.approve_requirements(&requirements).await.unwrap();
        assert!(store.authorize_requirements(requirements).await.is_ok());
    }
}
