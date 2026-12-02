use serde::Serialize;
use time::OffsetDateTime;
use uuid::Uuid;

use super::{DbStore, ServerError};

pub(crate) const MAX_FOLDER_DEPTH: i64 = 8;
const MAX_FOLDER_NAME_CHARS: usize = 120;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FolderRecord {
    pub id: Uuid,
    pub name: String,
    pub parent_id: Option<Uuid>,
    pub team_id: Option<Uuid>,
    pub owner_id: Option<Uuid>,
    pub doc_count: i64,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

impl FolderRecord {
    /// Folders nest only within one scope: a team, or one owner's personal space.
    pub(crate) fn same_scope(&self, team: Option<Uuid>, owner: Uuid) -> bool {
        self.team_id == team && (team.is_some() || self.owner_id == Some(owner))
    }
}

#[derive(sqlx::FromRow)]
struct FolderRow {
    id: String,
    name: String,
    parent_id: Option<String>,
    team_id: Option<String>,
    owner_id: Option<String>,
    doc_count: i64,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

impl TryFrom<FolderRow> for FolderRecord {
    type Error = ServerError;

    fn try_from(row: FolderRow) -> Result<Self, ServerError> {
        let parse = |raw: &str| {
            Uuid::parse_str(raw).map_err(|err| ServerError::Storage(format!("folder id: {err}")))
        };
        Ok(Self {
            id: parse(&row.id)?,
            name: row.name,
            parent_id: row.parent_id.as_deref().map(parse).transpose()?,
            team_id: row.team_id.as_deref().map(parse).transpose()?,
            owner_id: row.owner_id.as_deref().map(parse).transpose()?,
            doc_count: row.doc_count,
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum FolderListFilter {
    Team(Uuid),
    Personal(Uuid),
    /// The user's personal folders plus folders of every team they belong to.
    Member(Uuid),
}

pub(crate) fn missing() -> ServerError {
    ServerError::NotFound {
        code: "FOLDER_NOT_FOUND",
        message: "folder was not found".into(),
    }
}

pub(crate) fn invalid(code: &'static str, message: &str) -> ServerError {
    ServerError::InvalidInput {
        code,
        message: message.into(),
    }
}

pub(crate) fn validate_name(raw: &str) -> Result<String, ServerError> {
    let name = raw.trim();
    if !(1..=MAX_FOLDER_NAME_CHARS).contains(&name.chars().count()) {
        return Err(invalid(
            "INVALID_FOLDER_NAME",
            "folder name must contain 1 to 120 characters after trimming",
        ));
    }
    Ok(name.to_owned())
}

fn db_error(source: sqlx::Error) -> ServerError {
    ServerError::DbQuery {
        context: "folder operation",
        source,
    }
}

macro_rules! fields {
    () => {
        "CAST(folders.id AS TEXT) id, folders.name, CAST(folders.parent_id AS TEXT) parent_id,
        CAST(folders.team_id AS TEXT) team_id, CAST(folders.owner_id AS TEXT) owner_id,
        (SELECT COUNT(*) FROM docs d WHERE d.folder_id = folders.id AND d.trashed_at IS NULL) doc_count,
        folders.created_at, folders.updated_at"
    };
}

// Ancestors from the folder itself up to its root. The depth guard bounds a corrupted cycle.
const ANCESTORS: &str = "WITH RECURSIVE up(id, parent_id, depth) AS (
        SELECT id, parent_id, 1 FROM folders WHERE id = $1
        UNION ALL SELECT f.id, f.parent_id, up.depth + 1 FROM folders f JOIN up ON f.id = up.parent_id
        WHERE up.depth < 64)
    SELECT CAST(id AS TEXT) FROM up ORDER BY depth";
// Height of the subtree rooted at the folder, counting the folder itself.
const HEIGHT: &str = "WITH RECURSIVE down(id, depth) AS (
        SELECT id, 1 FROM folders WHERE id = $1
        UNION ALL SELECT f.id, down.depth + 1 FROM folders f JOIN down ON f.parent_id = down.id
        WHERE down.depth < 64)
    SELECT CAST(MAX(depth) AS BIGINT) FROM down";

fn too_deep() -> ServerError {
    invalid(
        "FOLDER_DEPTH_EXCEEDED",
        "folders may nest at most 8 levels deep",
    )
}

fn scope_mismatch() -> ServerError {
    invalid(
        "FOLDER_SCOPE_MISMATCH",
        "the parent folder belongs to a different team or owner",
    )
}

impl DbStore {
    pub(crate) async fn folder(&self, key: Uuid) -> Result<Option<FolderRecord>, ServerError> {
        let row: Option<FolderRow> = database!(self, read_pool, |pool, id, _now| {
            sqlx::query_as(concat!("SELECT ", fields!(), " FROM folders WHERE id = $1"))
                .bind(id(key))
                .fetch_optional(pool)
                .await
                .map_err(db_error)?
        });
        row.map(FolderRecord::try_from).transpose()
    }

    pub(crate) async fn list_folders(
        &self,
        filter: FolderListFilter,
    ) -> Result<Vec<FolderRecord>, ServerError> {
        let (team, personal, member) = match filter {
            FolderListFilter::Team(team) => (Some(team), None, None),
            FolderListFilter::Personal(user) => (None, Some(user), None),
            FolderListFilter::Member(user) => (None, Some(user), Some(user)),
        };
        let rows: Vec<FolderRow> = database!(self, read_pool, |pool, id, _now| {
            sqlx::query_as(concat!(
                "SELECT ",
                fields!(),
                " FROM folders
                WHERE team_id = $1
                   OR (team_id IS NULL AND owner_id = $2)
                   OR team_id IN (SELECT team_id FROM team_members WHERE user_id = $3)
                ORDER BY lower(name), id"
            ))
            .bind(team.map(id))
            .bind(personal.map(id))
            .bind(member.map(id))
            .fetch_all(pool)
            .await
            .map_err(db_error)?
        });
        rows.into_iter().map(FolderRecord::try_from).collect()
    }

    /// Creates a folder after checking the parent's scope and the nesting limit in one transaction.
    pub(crate) async fn insert_folder(
        &self,
        name: &str,
        parent: Option<Uuid>,
        owner: Uuid,
        team: Option<Uuid>,
    ) -> Result<FolderRecord, ServerError> {
        let name = validate_name(name)?;
        let key = Uuid::now_v7();
        let postgres = matches!(self, Self::Postgres(_));
        database!(self, write_pool, |pool, id, now| {
            let mut tx = pool.begin().await.map_err(db_error)?;
            if postgres {
                sqlx::query("LOCK TABLE folders IN SHARE ROW EXCLUSIVE MODE")
                    .execute(&mut *tx)
                    .await
                    .map_err(db_error)?;
            }
            if let Some(parent) = parent {
                let row: FolderRow =
                    sqlx::query_as(concat!("SELECT ", fields!(), " FROM folders WHERE id = $1"))
                        .bind(id(parent))
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(db_error)?
                        .ok_or_else(missing)?;
                if !FolderRecord::try_from(row)?.same_scope(team, owner) {
                    return Err(scope_mismatch());
                }
                let ancestors: Vec<String> = sqlx::query_scalar(ANCESTORS)
                    .bind(id(parent))
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(db_error)?;
                if ancestors.len() as i64 >= MAX_FOLDER_DEPTH {
                    return Err(too_deep());
                }
            }
            let now = now();
            let row: FolderRow = sqlx::query_as(concat!(
                "INSERT INTO folders (id, name, parent_id, owner_id, team_id, created_at, updated_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $6) RETURNING ",
                fields!()
            ))
            .bind(id(key))
            .bind(&name)
            .bind(parent.map(id))
            .bind(id(owner))
            .bind(team.map(id))
            .bind(now)
            .fetch_one(&mut *tx)
            .await
            .map_err(db_error)?;
            tx.commit().await.map_err(db_error)?;
            FolderRecord::try_from(row)
        })
    }

    /// Renames or moves a folder. `parent` is `None` to keep the parent and `Some(None)` to move
    /// to the root. Moves reject cycles and subtrees that would exceed the nesting limit.
    pub(crate) async fn update_folder(
        &self,
        key: Uuid,
        name: Option<&str>,
        parent: Option<Option<Uuid>>,
    ) -> Result<FolderRecord, ServerError> {
        let name = name.map(validate_name).transpose()?;
        let postgres = matches!(self, Self::Postgres(_));
        database!(self, write_pool, |pool, id, now| {
            let mut tx = pool.begin().await.map_err(db_error)?;
            if postgres {
                sqlx::query("LOCK TABLE folders IN SHARE ROW EXCLUSIVE MODE")
                    .execute(&mut *tx)
                    .await
                    .map_err(db_error)?;
            }
            let current: FolderRow =
                sqlx::query_as(concat!("SELECT ", fields!(), " FROM folders WHERE id = $1"))
                    .bind(id(key))
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(db_error)?
                    .ok_or_else(missing)?;
            let current = FolderRecord::try_from(current)?;
            if let Some(Some(parent)) = parent {
                let row: FolderRow =
                    sqlx::query_as(concat!("SELECT ", fields!(), " FROM folders WHERE id = $1"))
                        .bind(id(parent))
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(db_error)?
                        .ok_or_else(missing)?;
                let target = FolderRecord::try_from(row)?;
                if target.team_id != current.team_id
                    || (current.team_id.is_none() && target.owner_id != current.owner_id)
                {
                    return Err(scope_mismatch());
                }
                let ancestors: Vec<String> = sqlx::query_scalar(ANCESTORS)
                    .bind(id(parent))
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(db_error)?;
                if ancestors.iter().any(|a| *a == key.to_string()) {
                    return Err(invalid(
                        "FOLDER_CYCLE",
                        "a folder cannot move into itself or one of its subfolders",
                    ));
                }
                let height: Option<i64> = sqlx::query_scalar(HEIGHT)
                    .bind(id(key))
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(db_error)?;
                if ancestors.len() as i64 + height.unwrap_or(1) > MAX_FOLDER_DEPTH {
                    return Err(too_deep());
                }
            }
            let row: FolderRow = sqlx::query_as(concat!(
                "UPDATE folders SET name = COALESCE($1, name),
                    parent_id = CASE WHEN $2 THEN $3 ELSE parent_id END, updated_at = $4
                 WHERE id = $5 RETURNING ",
                fields!()
            ))
            .bind(name)
            .bind(parent.is_some())
            .bind(parent.flatten().map(id))
            .bind(now())
            .bind(id(key))
            .fetch_one(&mut *tx)
            .await
            .map_err(db_error)?;
            tx.commit().await.map_err(db_error)?;
            FolderRecord::try_from(row)
        })
    }

    /// Active documents in one sync scope: a team's documents, or one owner's personal documents.
    pub(crate) async fn scoped_doc_ids(
        &self,
        team: Option<Uuid>,
        owner: Uuid,
    ) -> Result<Vec<Uuid>, ServerError> {
        let ids: Vec<String> = database!(self, read_pool, |pool, id, _now| {
            sqlx::query_scalar(
                "SELECT CAST(id AS TEXT) FROM docs WHERE trashed_at IS NULL
                 AND (team_id = $1 OR ($1 IS NULL AND team_id IS NULL AND owner_id = $2))
                 ORDER BY slug",
            )
            .bind(team.map(id))
            .bind(id(owner))
            .fetch_all(pool)
            .await
            .map_err(db_error)?
        });
        ids.iter()
            .map(|raw| {
                Uuid::parse_str(raw).map_err(|err| ServerError::Storage(format!("doc id: {err}")))
            })
            .collect()
    }

    /// Deletes a folder and its subfolders. Their documents move to the root through
    /// `docs.folder_id ON DELETE SET NULL`.
    pub(crate) async fn delete_folder(&self, key: Uuid) -> Result<(), ServerError> {
        let deleted = database!(self, write_pool, |pool, id, _now| {
            sqlx::query("DELETE FROM folders WHERE id = $1")
                .bind(id(key))
                .execute(pool)
                .await
                .map_err(db_error)?
                .rows_affected()
        });
        if deleted == 0 {
            return Err(missing());
        }
        Ok(())
    }
}
