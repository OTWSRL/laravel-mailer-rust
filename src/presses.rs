//! How often one person may do what reaches other people or takes something away: send a test
//! email, send a logged one again, delete from the log. The count is in the database, so it holds
//! for every copy of the application. An address has the same limits, whoever writes to it.

use laravel::db::{self, Condition, col, values};
use laravel::time::ToSpan;

use crate::notice::mark;
use crate::store::now;

const PRESSES: &str = "mailer_presses";

/// What somebody did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum What {
    Test,
    Again,
    Delete,
}

impl What {
    const fn key(self) -> &'static str {
        match self {
            Self::Test => "test",
            Self::Again => "again",
            Self::Delete => "delete",
        }
    }

    /// How often in an hour.
    const fn most(self) -> u64 {
        match self {
            Self::Test => 20,
            Self::Again | Self::Delete => 60,
        }
    }

    pub(crate) const fn refused(self) -> &'static str {
        match self {
            Self::Test => {
                "You sent 20 test emails in the last hour, or this address got as many. Wait a while before you send \
                 another."
            }
            Self::Again => {
                "You sent 60 emails again in the last hour, or this address got as many. Wait a while before you send \
                 another."
            }
            Self::Delete => "You deleted from the log 60 times in the last hour. Wait a while before you do it again.",
        }
    }
}

/// Counts one more by the user `user`, and says whether it is within their limit, and within the same for the
/// address `to`: whoever may make accounts has the limits of as many people as they like.
///
/// It is written down first and counted after it, so that of many at once no more go through than
/// one after the other.
pub(crate) async fn may(user: i64, what: What, to: Option<&str>) -> laravel::Result<bool> {
    let at = now();
    let about = to.map(mark);
    let id: i64 = db::table(PRESSES)
        .insert_get_id(
            values! { user_id: user, what: what.key(), about: about.as_deref(), created_at: at },
            "id",
        )
        .await?;
    let lately = async |whose: Condition| {
        db::table(PRESSES)
            .filter(whose)
            .filter(col("what").eq(what.key()))
            .filter(col("created_at").gt(at - 1.hour()))
            .use_write_connection()
            .count()
            .await
    };
    let is_theirs = lately(col("user_id").eq(user)).await? <= what.most();
    let is_within = match about {
        Some(about) if is_theirs => lately(col("about").eq(about)).await? <= what.most(),
        _ => is_theirs,
    };
    if is_within {
        return Ok(true);
    }
    // One that was refused doesn't count: the limit ends an hour after the ones that went through.
    db::table(PRESSES).filter(col("id").eq(id)).delete().await?;

    Ok(false)
}

/// Deletes the marks that no limit counts any more.
pub(crate) async fn sweep() -> laravel::Result<()> {
    db::table(PRESSES)
        .filter(col("created_at").lt(now() - 2.hours()))
        .delete()
        .await?;

    Ok(())
}
