//! Dev-mode seed data.
//!
//! Pours a fixed cast of users, courses, memberships, documents,
//! conversations and messages into the live DB so a fresh dev clone (or a
//! branch DB that's been blown away with `scripts/dev-db.sh refresh`) has
//! something to log into and click around. Strictly opt-in: every entry
//! point that calls [`run_seed`] also asserts `MINERVA_DEV_MODE=true`, so
//! prod can never trigger this even with a malformed config.
//!
//! ## Wipe strategy
//!
//! Re-running the seeder must produce a deterministic state, but the
//! developer's hand-created rows must survive. We square that by tagging
//! every row the seeder inserts in the `seeds` registry table (one row per
//! `(table_name, pk)`); the wipe walks that registry in FK-respecting
//! order and `DELETE`s those exact rows before re-inserting. Anything the
//! developer made by hand isn't tagged, so it's left alone.
//!
//! Some tables (course_members, documents, conversations, messages) are
//! also reachable through `ON DELETE CASCADE` from `courses`. We still
//! register them individually so the seeder can also clean up "orphans"
//! (a row whose course was deleted by hand but whose tag stayed); the
//! tag-driven DELETE no-ops on the cascaded rows and removes the orphans.
//!
//! ## Embedding
//!
//! Seeded courses are pinned to a *local* fastembed provider (`local` /
//! `sentence-transformers/all-MiniLM-L6-v2`, 384-dim) so the worker can
//! actually embed the documents without an OpenAI key in your dev shell.
//! `upload_or_dedup` writes the source bytes under `{docs_path}/{course_id}/`
//! and inserts the row in `status = 'pending'`; the background worker then
//! claims it on the next tick.

use std::collections::HashSet;

use serde::Serialize;
use uuid::Uuid;

use crate::error::AppError;
use crate::routes::documents::upload_or_dedup;
use crate::state::AppState;

/// Per-table counts of what the seeder inserted, plus what the wipe step
/// cleaned up before it. Serialised verbatim to the admin endpoint
/// response so the UI can render a "seeded N users, N courses, ..." toast.
#[derive(Debug, Serialize)]
pub struct SeedReport {
    pub admin_eppn: String,
    pub admin_user_id: Uuid,
    pub users: usize,
    pub courses: usize,
    pub course_members: usize,
    pub documents: usize,
    pub conversations: usize,
    pub messages: usize,
    /// Figures attached to the teacher-guide fixture document, shown on
    /// one seeded reply and indexed by the scheduler's figure sweep.
    pub figures: usize,
    pub external_invites: usize,
    /// Rows in the student-chat ledger (`usage_daily`), one per
    /// (student, course, day, model).
    pub usage_rows: usize,
    /// Rows in the pipeline / classification ledger
    /// (`workspace_token_usage`).
    pub pipeline_usage_rows: usize,
    pub wiped: WipeReport,
}

/// Counts of rows actually deleted by the wipe step (i.e. registry tags
/// that pointed at a still-present row). Cascaded deletes don't bump
/// these counters; they're folded into the parent table's count.
#[derive(Debug, Default, Serialize)]
pub struct WipeReport {
    pub messages: u64,
    pub conversations: u64,
    pub documents: u64,
    pub usage_rows: u64,
    pub pipeline_usage_rows: u64,
    pub course_members: u64,
    pub external_invites: u64,
    pub courses: u64,
    pub users: u64,
    pub course_dirs_removed: u64,
    pub qdrant_collections_removed: u64,
}

/// Order of tables when walking the `seeds` registry to wipe. Children
/// first, then parents, so FKs without `ON DELETE CASCADE` (and there
/// are some - `external_auth_invites.created_by` -> `users.id`, for
/// instance) don't block the parent delete. The course bytes-on-disk
/// dir and Qdrant collection are taken care of out-of-band before the
/// `courses` row goes; see [`wipe`].
const WIPE_TABLE_ORDER: &[&str] = &[
    "messages",
    "conversations",
    "documents",
    // The two ledgers hold FKs to both `courses` and `users` without
    // ON DELETE CASCADE, so they have to go before either parent or
    // the course delete below fails on a constraint violation.
    "usage_daily",
    "workspace_token_usage",
    "course_members",
    "external_auth_invites",
    "chat_model_latency",
    "chat_models",
    // Its bindings, NRPS contexts and sync runs cascade from it; it has
    // to go before `users` because `created_by` does not cascade.
    "lti_platforms",
    "courses",
    // Fixture plans for the credit transfer workspace; their versions
    // cascade. Only plans the seed inserted are tagged, never real ones.
    "syllabus_plans",
    // Fixture rulebook entries, same rule; their files cascade.
    "rulebook_pages",
    "users",
];

/// Run the destructive wipe + re-insert. The caller is expected to have
/// already verified `MINERVA_DEV_MODE = true`; we re-check anyway as
/// defense in depth (a stale CLI build pointed at the wrong env would
/// otherwise nuke production fixtures).
///
/// `admin_eppn` is the eppn of the human operator running the seeder.
/// They must already have a `users` row (i.e. they've logged in at least
/// once) - we use their id to set ownership on the two "admin-owned"
/// fixture courses and to enrol them as a student/teacher in one of the
/// other-owner courses.
pub async fn run_seed(state: &AppState, admin_eppn: &str) -> Result<SeedReport, AppError> {
    if !state.config.dev_mode {
        return Err(AppError::Forbidden);
    }

    let admin = minerva_db::queries::users::find_by_eppn(&state.db, admin_eppn)
        .await?
        .ok_or_else(|| {
            AppError::bad_request_with(
                "dev_seed.admin_eppn_unknown",
                [("eppn", admin_eppn.to_string())],
            )
        })?;
    let admin_id = admin.id;
    if !crate::auth::user_from_row(admin).role.is_admin() && !state.config.is_admin(admin_eppn) {
        // Defense in depth - the HTTP handler also gates on admin role,
        // but the CLI bin doesn't, so the bouncer has to live here too.
        // The DB-role check covers admins demoted out of MINERVA_ADMINS
        // who still have a `role='admin'` row; the env check covers
        // freshly-added admins who haven't logged in since the env
        // change.
        return Err(AppError::Forbidden);
    }

    let wiped = wipe(state).await?;

    // ---- Users -------------------------------------------------------
    //
    // Six fresh users covering the role variations a developer hits
    // most often in the wild. The admin themselves is NOT in this list -
    // they already exist (we just looked them up), and the fixture
    // courses key off the admin's own id for ownership / membership.
    let teacher =
        upsert_seed_user(state, "seed-teacher@dev.local", "Tess Teacher", "teacher").await?;
    let integrator = upsert_seed_user(
        state,
        "seed-integrator@dev.local",
        "Iris Integrator",
        "integrator",
    )
    .await?;
    let alice = upsert_seed_user(state, "seed-alice@dev.local", "Alice Student", "student").await?;
    let bob = upsert_seed_user(state, "seed-bob@dev.local", "Bob Student", "student").await?;
    let carol = upsert_seed_user(state, "seed-carol@dev.local", "Carol Student", "student").await?;
    let dan = upsert_seed_user(state, "seed-dan@dev.local", "Dan Student", "student").await?;
    let ext_guest =
        upsert_seed_user(state, "ext:seed-guest@dev.local", "Gigi Guest", "student").await?;

    // Make every seed user privacy-acknowledged so the chat UI doesn't
    // immediately put them through the disclosure modal. (Skipping this
    // makes manually clicking through every fixture user tedious.)
    for u in [teacher, integrator, alice, bob, carol, dan, ext_guest] {
        let _ = minerva_db::queries::users::acknowledge_privacy(&state.db, u).await?;
    }

    // ---- External-auth invite (so the ext: user is "real") -----------
    //
    // The ext user's row exists; the invite gives the operator a
    // callback URL they can paste in a private window to log in as the
    // guest without going through Shib. We expire it 60 days out.
    let invite_id = Uuid::new_v4();
    let jti = Uuid::new_v4();
    sqlx::query!(
        r#"INSERT INTO external_auth_invites
           (id, jti, eppn, display_name, created_by, expires_at)
           VALUES ($1, $2, $3, $4, $5, NOW() + INTERVAL '60 days')"#,
        invite_id,
        jti,
        "ext:seed-guest@dev.local",
        Some("Gigi Guest".to_string()),
        admin_id,
    )
    .execute(&state.db)
    .await?;
    track(state, "external_auth_invites", invite_id).await?;

    // ---- Courses -----------------------------------------------------
    //
    // Four courses spanning the configuration matrix the developer
    // most commonly needs to switch between:
    //
    //   1. "Intro Programming" - simple strategy, admin owns,
    //      students enrolled. The boring baseline.
    //   2. "Advanced Algorithms" - FLARE strategy, admin owns,
    //      students enrolled. Exercises the iterative-retrieval path.
    //   3. "Web Development" - FLARE + tool_use_enabled (agentic),
    //      `teacher` owns, admin enrolled as a student. Lets you see
    //      a tool-use course from the student angle without leaving
    //      your admin login.
    //   4. "Database Systems" - simple, `teacher` owns, admin NOT
    //      enrolled at all. Exercises the "course exists but I can't
    //      see it" code path (hidden in the course list).
    let intro = create_seed_course(
        state,
        SeedCourse {
            name: "Intro Programming (seed)",
            description: Some("Simple strategy. Owned by the calling admin."),
            owner_id: admin_id,
            strategy: "simple",
            tool_use_enabled: false,
            semester_label: "VT2026",
            archived: false,
            // Generous enough that clicking around never trips it, but
            // present, so the per-student column is exercised.
            student_cap_cents: 25,
        },
    )
    .await?;
    let algos = create_seed_course(
        state,
        SeedCourse {
            name: "Advanced Algorithms (seed)",
            description: Some("FLARE retrieval. Owned by the calling admin."),
            owner_id: admin_id,
            strategy: "flare",
            tool_use_enabled: false,
            semester_label: "VT2026",
            archived: false,
            student_cap_cents: 0,
        },
    )
    .await?;
    let web = create_seed_course(
        state,
        SeedCourse {
            name: "Web Development (seed)",
            description: Some(
                "FLARE + tool use (agentic). Other-teacher-owned, admin is a student.",
            ),
            owner_id: teacher,
            strategy: "flare",
            tool_use_enabled: true,
            semester_label: "VT2026",
            archived: false,
            student_cap_cents: 0,
        },
    )
    .await?;
    let db_sys = create_seed_course(
        state,
        SeedCourse {
            name: "Database Systems (seed)",
            description: Some("Simple strategy. Other-teacher-owned, admin not enrolled."),
            owner_id: teacher,
            strategy: "simple",
            tool_use_enabled: false,
            semester_label: "VT2026",
            archived: false,
            student_cap_cents: 0,
        },
    )
    .await?;
    let discrete = create_seed_course(
        state,
        SeedCourse {
            name: "Discrete Math (seed)",
            description: Some("Archived HT2025 offering. Still carries last term's spend."),
            owner_id: teacher,
            strategy: "simple",
            tool_use_enabled: false,
            semester_label: "HT2025",
            archived: true,
            student_cap_cents: 0,
        },
    )
    .await?;

    // ---- Course memberships -----------------------------------------
    //
    // The owner is always also a `teacher` member of their own course
    // (mirroring what `POST /api/courses` does at line 249 of
    // routes/courses.rs). Without that the home page + chat sidebar
    // (both membership-driven) show the course as missing even though
    // the user owns it. Easy to get wrong - I did get it wrong on the
    // first cut and the admin saw 1 of their 3 courses instead of 3.
    //
    // `db_sys` deliberately has zero overlap with the admin so the
    // "hidden course" case isn't a trick of role-promotion timing.
    let mut member_count = 0usize;
    for (course_id, role, user_id) in [
        // Intro: admin owns + is its teacher; students + TA enrolled.
        (intro, "teacher", admin_id),
        (intro, "student", alice),
        (intro, "student", bob),
        (intro, "student", carol),
        (intro, "ta", dan),
        // Algorithms: admin owns + is its teacher; smaller cohort.
        (algos, "teacher", admin_id),
        (algos, "student", alice),
        (algos, "student", bob),
        // Web: seed-teacher owns + is its teacher; admin in as
        // student, plus an ext: guest so the obfuscation path has
        // something to obfuscate.
        (web, "teacher", teacher),
        (web, "student", admin_id),
        (web, "student", carol),
        (web, "student", ext_guest),
        // DB sys: seed-teacher owns + is its teacher; admin
        // deliberately absent.
        (db_sys, "teacher", teacher),
        (db_sys, "student", bob),
        (db_sys, "student", dan),
        // Discrete Math: archived, so it only has to be complete
        // enough to show up in last term's lists.
        (discrete, "teacher", teacher),
        (discrete, "student", alice),
    ] {
        minerva_db::queries::workspaces::add_member(&state.db, course_id, user_id, role).await?;
        // Composite-PK table; encode the pair as `course_id:user_id`
        // so the registry can target the right row at wipe time.
        track_composite(state, "course_members", &format!("{course_id}:{user_id}")).await?;
        member_count += 1;
    }

    // ---- Documents ---------------------------------------------------
    //
    // One short text doc per course so chat retrieval has something to
    // ground against. `upload_or_dedup` writes the bytes to disk + inserts
    // the row in status='pending'; the background worker will chunk and
    // embed them (local provider, no OpenAI key required) on its next
    // tick. The bodies are deliberately tiny so embedding finishes in
    // a few seconds even on a cold worker.
    let mut doc_count = 0usize;
    for (course_id, filename, body) in [
        (intro, "intro-syllabus.txt", FIXTURE_DOC_INTRO),
        (intro, "intro-week1.txt", FIXTURE_DOC_INTRO_WEEK1),
        (algos, "algos-syllabus.txt", FIXTURE_DOC_ALGOS),
        (web, "web-overview.txt", FIXTURE_DOC_WEB),
        (db_sys, "db-syllabus.txt", FIXTURE_DOC_DB),
    ] {
        let row = upload_or_dedup(
            state,
            course_id,
            filename,
            "text/plain",
            body.as_bytes(),
            admin_id, // attribution: the operator who ran the seed
            None,
            Some("dev_seed"),
            Some(filename), // unique-per-course (every fixture filename differs)
        )
        .await?;
        track(state, "documents", row.id).await?;
        doc_count += 1;
    }

    // ---- Figures -----------------------------------------------------
    //
    // Real figures from the teacher guide as the Olympus worker extracts
    // them (crop, caption, context, CLIP vector), attached to a fixture
    // document, so the reply-figures UI and figure retrieval work in dev
    // without a GPU. The scheduler's indexing sweep pushes them to Qdrant
    // on its next tick, like any freshly ingested figure.
    let guide = upload_or_dedup(
        state,
        intro,
        "minerva-teacher-guide.txt",
        "text/plain",
        FIXTURE_DOC_TEACHER_GUIDE.as_bytes(),
        admin_id,
        None,
        Some("dev_seed"),
        Some("minerva-teacher-guide.txt"),
    )
    .await?;
    track(state, "documents", guide.id).await?;
    doc_count += 1;
    let figure_ids = seed_figures(state, intro, guide.id).await?;

    // ---- Conversations + messages -----------------------------------
    //
    // A handful of conversations spread across users so the teacher
    // conversations-page list isn't empty and the per-student sidebar
    // shows prior history on login. We hard-code the message text
    // rather than running the LLM; the goal is fixture coverage, not a
    // realistic chat transcript.
    //
    // One turn carries a retrieval set. The sources panel, its
    // citation badges and its per-source expand toggle only exist on a
    // message with `chunks_used`, so without a fixture that whole
    // surface is unreachable in dev and invisible to the real-browser
    // a11y pass.
    let mut convo_count = 0usize;
    let mut msg_count = 0usize;
    for (course_id, user_id, user_msg, assistant_msg, chunks, with_figures) in [
        // Admin gets one conversation per course they participate in, so
        // switching courses doesn't always greet them with an empty
        // sidebar. They own intro + algos and are enrolled in web; db_sys
        // is intentionally excluded.
        (
            intro,
            admin_id,
            "Show me the late submission policy.",
            "Late submissions lose 10% per day, capped at 50% off [#1]. Resubmissions are allowed up to one week after the original deadline [#2].",
            FIXTURE_CHUNKS_INTRO,
            false,
        ),
        // The one reply with figures: what the reply-figures strip under
        // an answer looks like, without an LLM or Olympus in dev.
        (
            intro,
            admin_id,
            "How do I add Minerva to my Moodle course?",
            "First activate Minerva under LTI External tools so it shows in the activity chooser:\n\n[Figure 1]\n\nThen turn editing on and pick Minerva from the activity chooser:\n\n[Figure 2]\n\nOpen it once and pick the Minerva course to link. Students then use the same assistant inside the activity.",
            &[],
            true,
        ),
        (
            algos,
            admin_id,
            "What's the grading breakdown?",
            "40% weekly problem sets, 25% midterm, 35% final exam. Problem sets due each Sunday at 23:59.",
            &[],
            false,
        ),
        (
            web,
            admin_id,
            "Which router does this course use?",
            "Tanstack Router on the frontend.",
            &[],
            false,
        ),
        // Plus a few seed-student conversations so the teacher
        // dashboard for those courses has cross-user data to show.
        (
            intro,
            alice,
            "What does the syllabus say about late submissions?",
            "Late submissions lose 10% per day. See the syllabus document.",
            &[],
            false,
        ),
        (
            intro,
            bob,
            "When is the first assignment due?",
            "Week 2, Friday at 23:59. The full schedule is in the syllabus.",
            &[],
            false,
        ),
        (
            algos,
            alice,
            "Can you summarise the algorithms covered in week 1?",
            "Week 1 covers asymptotic analysis, master theorem, and divide-and-conquer.",
            &[],
            false,
        ),
        (
            web,
            ext_guest,
            "Is this course taught in English?",
            "Yes - all materials and lectures are in English.",
            &[],
            false,
        ),
    ] {
        let chunks_json = (!chunks.is_empty()).then(|| serde_json::json!(chunks));
        let conv_id = Uuid::new_v4();
        minerva_db::queries::conversations::create(&state.db, conv_id, course_id, user_id).await?;
        track(state, "conversations", conv_id).await?;
        convo_count += 1;

        let user_msg_id = Uuid::new_v4();
        minerva_db::queries::conversations::insert_message(
            &state.db,
            user_msg_id,
            conv_id,
            "user",
            user_msg,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            false,
        )
        .await?;
        track(state, "messages", user_msg_id).await?;
        msg_count += 1;

        let asst_msg_id = Uuid::new_v4();
        minerva_db::queries::conversations::insert_message(
            &state.db,
            asst_msg_id,
            conv_id,
            "assistant",
            assistant_msg,
            chunks_json.as_ref(),
            Some("seed-fixture"),
            Some(0),
            Some(0),
            Some(0),
            Some(0),
            None,
            None,
            None,
            None,
            None,
            false,
        )
        .await?;
        track(state, "messages", asst_msg_id).await?;
        msg_count += 1;
        if with_figures {
            minerva_db::queries::visual_extraction::insert_message_figures(
                &state.db,
                asst_msg_id,
                &figure_ids,
            )
            .await?;
        }
    }

    // ---- AI spend ledger ---------------------------------------------
    //
    // The teacher portal (/teacher/usage) and the admin usage tab read
    // `usage_daily` (student chat) and `workspace_token_usage` (ingest and
    // classification). With neither populated both pages render an
    // empty shell, which is exactly the state that hides layout, copy
    // and rounding bugs. Seed five weeks of weekday traffic across all
    // four courses, split so the calling admin and `seed-teacher` each
    // own a populated pair.
    //
    // The rows carry a real model id so the on-read pricing join lands:
    // spend is never stored, it is tokens x the model's current rate.
    seed_alt_chat_model(state).await?;
    seed_chat_model_latency(state).await?;
    let usage_rows = seed_usage_ledger(
        state,
        &[
            UsagePlan {
                course_id: intro,
                students: vec![alice, bob, carol],
                prompt_per_student: 95_000,
                completion_per_student: 26_000,
                research_share: 0,
                alt_model_from_day: None,
                days: 0..USAGE_WINDOW_DAYS,
            },
            UsagePlan {
                course_id: algos,
                students: vec![alice, bob],
                prompt_per_student: 120_000,
                completion_per_student: 34_000,
                research_share: 0,
                // Algorithms ran on a paid non-Cerebras provider earlier
                // in the term, so the provider breakdown has two rows
                // and the "who gets billed" copy has both cases to show.
                alt_model_from_day: Some(18),
                days: 0..USAGE_WINDOW_DAYS,
            },
            UsagePlan {
                course_id: web,
                students: vec![carol, dan, ext_guest],
                prompt_per_student: 130_000,
                completion_per_student: 38_000,
                // Web Development is the tool-use course, so a third of
                // its tokens belong to the research phase.
                research_share: 33,
                alt_model_from_day: None,
                days: 0..USAGE_WINDOW_DAYS,
            },
            UsagePlan {
                course_id: db_sys,
                students: vec![bob, dan],
                prompt_per_student: 110_000,
                completion_per_student: 30_000,
                research_share: 0,
                // Same provider switch on the teacher's side of the
                // fixture, so both owners' spend views have two
                // differently-billed providers to show.
                alt_model_from_day: Some(24),
                days: 0..USAGE_WINDOW_DAYS,
            },
            UsagePlan {
                course_id: discrete,
                students: vec![alice],
                prompt_per_student: 70_000,
                completion_per_student: 18_000,
                research_share: 0,
                alt_model_from_day: None,
                // Last term's course: spend stops where the term did.
                days: 16..USAGE_WINDOW_DAYS,
            },
        ],
    )
    .await?;
    let pipeline_usage_rows = seed_pipeline_ledger(state, &[intro, algos, web, db_sys]).await?;
    seed_credit_transfer(state, admin_id).await?;
    seed_lti_roster_sync(state, admin_id, intro, algos, web).await?;

    // Give `seed-teacher` a cap their seeded spend sits comfortably
    // under, so the portal shows a real limit and a progress bar rather
    // than "unlimited". Deliberately not tight: a dev chatting in a
    // seeded course must not trip the owner cap mid-session. The
    // calling admin keeps whatever cap their own row already carries.
    minerva_db::queries::users::update_owner_daily_cost_limit_usd(
        &state.db,
        teacher,
        rust_decimal::Decimal::new(SEED_TEACHER_DAILY_CAP_CENTS, 2),
    )
    .await?;

    Ok(SeedReport {
        admin_eppn: admin_eppn.to_string(),
        admin_user_id: admin_id,
        users: 7, // teacher, integrator, alice, bob, carol, dan, ext_guest
        courses: 5,
        course_members: member_count,
        documents: doc_count,
        conversations: convo_count,
        messages: msg_count,
        figures: figure_ids.len(),
        external_invites: 1,
        usage_rows,
        pipeline_usage_rows,
        wiped,
    })
}

/// One DSV plan of the credit transfer fixture.
struct SeedPlan {
    code: &'static str,
    name_sv: &'static str,
    name_en: &'static str,
    ects: f32,
    level: &'static str,
    /// The current version's modules: code, name, credits.
    modules: &'static [(&'static str, &'static str, f64)],
    /// Older versions, so the plan tab's history column has content.
    older: &'static [&'static str],
}

const SEED_PLANS: &[SeedPlan] = &[
    SeedPlan {
        code: "IB130N",
        name_sv: "Introduktion till data- och systemvetenskap",
        name_en: "Introduction to Computer and Systems Sciences",
        ects: 7.5,
        level: "G1N",
        modules: &[
            ("IDSI", "Inlämningsuppgift", 3.5),
            ("IDST", "Tentamen", 4.0),
        ],
        older: &[],
    },
    SeedPlan {
        code: "IB138N",
        name_sv: "Grundläggande programmering",
        name_en: "Basic Programming",
        ects: 7.5,
        level: "G1N",
        modules: &[
            ("PROG", "Programmeringsuppgifter", 3.0),
            ("TENT", "Tentamen", 4.5),
        ],
        older: &["HT2020"],
    },
    SeedPlan {
        code: "IB440C",
        name_sv: "Programmering 2",
        name_en: "Programming 2",
        ects: 7.5,
        level: "G2F",
        modules: &[
            ("PR2T", "Tentamen", 4.0),
            ("PR2I", "Inlämningsuppgift", 3.5),
        ],
        older: &["VT2015", "VT2013"],
    },
];

/// A credit transfer workspace with a few DSV plans, a few of SU's rules
/// and one assessed case owned by the operator, so the workspace page, its
/// tabs and the assessment cards render in dev and in the real-browser
/// a11y pass without an LLM, the plan archive or SU's web.
async fn seed_credit_transfer(state: &AppState, admin_id: Uuid) -> Result<(), AppError> {
    seed_rulebook(state).await?;
    for SeedPlan {
        code,
        name_sv,
        name_en,
        ects,
        level,
        modules,
        older,
    } in SEED_PLANS
    {
        // A dev database may already hold the real plan from a sync;
        // leave it alone and only tag what this seed created.
        let inserted = sqlx::query_scalar!(
            r#"INSERT INTO syllabus_plans (code, name_sv, name_en, education_type, ects)
               VALUES ($1, $2, $3, 'course', $4)
               ON CONFLICT (code) DO NOTHING
               RETURNING code"#,
            code,
            name_sv,
            name_en,
            ects,
        )
        .fetch_optional(&state.db)
        .await?;
        if inserted.is_none() {
            continue;
        }
        track_composite(state, "syllabus_plans", code).await?;
        let modules_json = serde_json::json!(modules
            .iter()
            .map(|(c, n, cr)| serde_json::json!({ "code": c, "name": n, "credits": cr }))
            .collect::<Vec<_>>());
        let versions = std::iter::once(("HT2026", 20262, true)).chain(
            older
                .iter()
                .enumerate()
                .map(|(i, v)| (*v, 20200 - i as i32, false)),
        );
        for (valid_from, term_id, current) in versions {
            for language in ["sv", "en"] {
                if !current && language == "en" {
                    continue;
                }
                let text = format!(
                    "[Page 1]\nKursplan {code} {name_sv}\nFördjupning: {level}\n\
                     Förväntade studieresultat\n- beskriva grundläggande begrepp\n"
                );
                // Never due: a seeded version must not send the
                // scheduler to SU's archive for a PDF that is not there.
                sqlx::query!(
                    r#"INSERT INTO syllabus_versions
                           (code, valid_from, valid_from_term_id, language, pdf_url, title,
                            content_hash, next_check_at, text, level, modules, page_count,
                            facts_parsed_at)
                       VALUES ($1, $2, $3, $4, $5, $6, $7, NOW() + INTERVAL '100 years',
                               $8, $9, $10, 1, NOW())"#,
                    code,
                    valid_from,
                    term_id,
                    language,
                    format!(
                        "https://albatross.it.su.se/api/education/educationplan/pdf/{code}/{valid_from}{}",
                        if language == "en" { "/en" } else { "" }
                    ),
                    format!("{code} {valid_from}"),
                    format!("seed-{code}-{valid_from}-{language}"),
                    current.then_some(text),
                    current.then_some(*level),
                    current.then_some(&modules_json),
                )
                .execute(&state.db)
                .await?;
            }
        }
    }

    let workspace_id = Uuid::new_v4();
    minerva_db::queries::workspaces::create_credit_transfer(
        &state.db,
        workspace_id,
        &minerva_db::queries::workspaces::CreateWorkspace {
            kind: minerva_core::models::WorkspaceKind::CreditTransfer.as_str(),
            name: "Credit transfer".to_string(),
            description: None,
            owner_id: admin_id,
            daily_cost_limit_usd: rust_decimal::Decimal::ZERO,
            conversation_soft_token_limit: None,
            conversation_hard_token_limit: None,
            model: None,
            temperature: None,
            context_ratio: None,
            max_chunks: None,
            min_score: None,
            strategy: None,
            tool_use_enabled: None,
            embedding_provider: None,
            embedding_model: None,
            reranker_model: None,
            system_prompt: None,
        },
        None,
    )
    .await?;
    track(state, "courses", workspace_id).await?;
    minerva_db::queries::workspaces::add_member(&state.db, workspace_id, admin_id, "teacher")
        .await?;

    let conv_id = Uuid::new_v4();
    minerva_db::queries::conversations::create(&state.db, conv_id, workspace_id, admin_id).await?;
    track(state, "conversations", conv_id).await?;
    minerva_db::queries::conversations::update_title(
        &state.db,
        conv_id,
        "KTH: DD1337 Programmeringsteknik",
    )
    .await?;

    let assessment: crate::strategy::credit_transfer::Assessment =
        serde_json::from_value(seed_assessment())
            .map_err(|e| AppError::Internal(format!("seed assessment fixture: {e}")))?;
    let user_msg_id = Uuid::new_v4();
    let asst_msg_id = Uuid::new_v4();
    for (id, role, content) in [
        (
            user_msg_id,
            "user",
            "Student wants this credited towards IB130N or anything equivalent.".to_string(),
        ),
        (
            asst_msg_id,
            "assistant",
            crate::strategy::credit_transfer::render_markdown(&assessment),
        ),
    ] {
        let assistant = role == "assistant";
        minerva_db::queries::conversations::insert_message(
            &state.db,
            id,
            conv_id,
            role,
            &content,
            None,
            assistant.then_some("seed-fixture"),
            assistant.then_some(0),
            assistant.then_some(0),
            assistant.then_some(0),
            assistant.then_some(3),
            assistant.then_some(SEED_ASSESSMENT_TRACE),
            None,
            assistant.then_some(0),
            None,
            None,
            false,
        )
        .await?;
        track(state, "messages", id).await?;
    }
    let json = serde_json::to_value(&assessment)
        .map_err(|e| AppError::Internal(format!("seed assessment: {e}")))?;
    minerva_db::queries::case_assessments::insert(
        &state.db,
        &minerva_db::queries::case_assessments::NewAssessment {
            message_id: asst_msg_id,
            conversation_id: conv_id,
            assessment: &json,
            best_code: Some("IB130N"),
            best_verdict: Some("partial"),
            candidate_count: 2,
        },
    )
    .await?;
    Ok(())
}

/// A rulebook entry the seed inserts; see [`seed_rulebook`].
struct SeedRule {
    slug: &'static str,
    title: &'static str,
    category: &'static str,
    /// The page's text; `None` when it has not been read.
    body: Option<&'static str>,
    fetch_error: Option<&'static str>,
    mirror_text: bool,
}

const SEED_RULE_CREDIT_TRANSFER: &str = "regler-och-handlaggningsordning-for-tillgodoraknande";

const SEED_RULES: &[SeedRule] = &[
    SeedRule {
        slug: SEED_RULE_CREDIT_TRANSFER,
        title: "Regler och handläggningsordning för tillgodoräknande",
        category: "Regler",
        body: Some(
            "Rektor har 2023-04-05 beslutat om Regler och handläggningsordning för \
             tillgodoräknande.\n\n## 1.1 Rätten till prövning av tillgodoräknande\n\n\
             Högskolan ska pröva om tidigare utbildning eller verksamhet kan godtas för \
             tillgodoräknande.",
        ),
        fetch_error: None,
        mirror_text: false,
    },
    SeedRule {
        slug: "regler-for-stipendier-med-aterbetalningskrav",
        title: "Regler för stipendier med återbetalningskrav",
        category: "Regler",
        body: Some("## Bakgrund\n\nStipendier kan i vissa fall förenas med återbetalningskrav."),
        fetch_error: None,
        mirror_text: true,
    },
    SeedRule {
        slug: "vagledning-for-validering",
        title: "Vägledning för validering",
        category: "Stöddokument",
        body: None,
        fetch_error: Some("http 503"),
        mirror_text: false,
    },
    SeedRule {
        slug: "handlaggningsordning-for-hantering-av-klagomal-fran-studenter-rorande-utbildning",
        title: "Handläggningsordning för hantering av klagomål från studenter rörande utbildning",
        category: "Handläggningsordning",
        body: None,
        fetch_error: None,
        mirror_text: false,
    },
];

/// One rulebook entry in each state the rules tab draws: read with its PDF
/// still to download, read and mirrored as its own text, failing, and not
/// read yet. The URLs are the real pages, so a dev scheduler that reaches
/// SU's web reads them over the fixtures; an entry already there from a
/// sync is left alone.
async fn seed_rulebook(state: &AppState) -> Result<(), AppError> {
    const SECTION: &str = "https://medarbetare.su.se/vart-su/styrning/regelboken/utbildning";
    for (position, rule) in SEED_RULES.iter().enumerate() {
        let url = format!("{SECTION}/{}", rule.slug);
        let content_hash = rule.body.map(|b| {
            minerva_pipeline::pipeline::compute_content_hash(
                minerva_app_core::rulebook_page::render_document(
                    rule.title,
                    rule.category,
                    &url,
                    b,
                )
                .as_bytes(),
            )
        });
        let inserted = sqlx::query_scalar!(
            r#"INSERT INTO rulebook_pages
                   (url, section_url, category, position, title, body, content_hash,
                    updated_on, last_checked_at, fetch_error, fetch_failures,
                    mirror_text, needs_selection)
               VALUES ($1, $2, $3, $4, $5, $6, $7,
                       CASE WHEN $6::TEXT IS NULL THEN NULL ELSE DATE '2026-08-24' END,
                       CASE WHEN $6::TEXT IS NULL AND $8::TEXT IS NULL THEN NULL ELSE NOW() END,
                       $8, CASE WHEN $8::TEXT IS NULL THEN 0 ELSE 1 END,
                       $9, FALSE)
               ON CONFLICT (url) DO NOTHING
               RETURNING url"#,
            url,
            SECTION,
            rule.category,
            position as i32,
            rule.title,
            rule.body,
            content_hash,
            rule.fetch_error,
            rule.mirror_text,
        )
        .fetch_optional(&state.db)
        .await?;
        if inserted.is_none() {
            continue;
        }
        track_composite(state, "rulebook_pages", &url).await?;
        if rule.slug == SEED_RULE_CREDIT_TRANSFER {
            sqlx::query!(
                r#"INSERT INTO rulebook_files (page_url, url, position, title)
                   VALUES ($1, $2, 0, 'Regler och handläggningsordning för tillgodoräknande')"#,
                url,
                "https://medarbetare.su.se/download/18.6e819c2d18d872f98df3cae0/1708691795277/\
                 Regler_och_handlaggningsordning_for_tillgodoraknande_2023.pdf",
            )
            .execute(&state.db)
            .await?;
        }
    }
    Ok(())
}

const SEED_ASSESSMENT_TRACE: &str = "Searching the DSV course plans for matching courses.\n\
    Comparing with 3: IB130N Introduktion till data- och systemvetenskap, \
    IB138N Grundläggande programmering, IB440C Programmering 2.\n\
    Done: 2 candidates, strongest IB130N (partial overlap).\n";

/// The fixture case's assessment, in the stored shape
/// (`strategy::credit_transfer::Assessment`): one partial match, one weak
/// candidate and one plan ruled out, so every part of the case view
/// has something to draw.
fn seed_assessment() -> serde_json::Value {
    let plan_url = |code: &str| {
        format!("https://albatross.it.su.se/api/education/educationplan/pdf/{code}/HT2026")
    };
    let module = |code: &str, name: &str, credits: f64| serde_json::json!({ "code": code, "name": name, "credits": credits });
    let outcome = |dsv: &str, page: u32, ext: Option<&str>, coverage: &str| {
        serde_json::json!({
            "dsv_outcome": dsv, "dsv_page": page, "external_outcome": ext,
            "external_page": ext.map(|_| 2), "coverage": coverage,
            "percent": (coverage == "partly").then_some(30),
        })
    };
    let topic = |dsv: &str, page: u32, ext: Option<&str>, coverage: &str| {
        serde_json::json!({
            "dsv_topic": dsv, "dsv_page": page, "external_topic": ext,
            "external_page": ext.map(|_| 1), "coverage": coverage,
            "percent": (coverage == "partly").then_some(40),
        })
    };
    let rule = "https://medarbetare.su.se/download/18.6e819c2d18d872f98df3cae0/1708691795277/\
        Regler_och_handlaggningsordning_for_tillgodoraknande_2023.pdf";
    serde_json::json!({
        "version": 4,
        "language": "en",
        "summary": "DD1337 covers most of IB130N's programming and computer systems outcomes at the same level, but not its networking outcomes. Under SU's rules the remaining question is whether the missing networking part is a substantial difference.",
        "external_courses": [{
            "file": "DD1337_kursplan.pdf", "attachment_id": null, "url": null,
            "source_url": "https://www.kth.se/student/kurser/kurs/kursplan/DD1337-20262.pdf",
            "code": "DD1337", "name": "Programmeringsteknik", "institution": "KTH",
            "credits": 7.5, "level": "G1N", "level_note": "First cycle",
            "outcome_count": 6, "examination": "lab assignments and a written exam",
        }],
        "candidates": [
            {
                "code": "IB130N", "name": "Introduktion till data- och systemvetenskap",
                "plan_version": "HT2026", "plan_language": "sv", "plan_url": plan_url("IB130N"),
                "dsv_credits": 7.5, "dsv_level": "G1N",
                "modules": [module("IDSI", "Inlämningsuppgift", 3.5), module("IDST", "Tentamen", 4.0)],
                "external_file": "DD1337_kursplan.pdf", "external_url": null,
                "external_credits": 7.5, "external_level": "G1N",
                "credits_match": "match", "level_match": "match",
                "verdict": "partial",
                "verdict_reason": "The programming, algorithm and data representation outcomes are covered at the same level. Operating systems are covered only as command-line use, and networking is absent from DD1337.",
                "overlap_note": "3 of 5 outcomes covered",
                "overlap_percent": { "low": 55, "high": 70 },
                "overlap_credits": 4.5,
                "outcomes": [
                    outcome("Describe how data is represented in a computer", 1, Some("Explain binary representation of numbers and text"), "covered"),
                    outcome("Write simple programs", 1, Some("Write structured programs using selection, iteration and functions"), "covered"),
                    outcome("Explain basic algorithms", 1, Some("Analyse simple algorithms"), "covered"),
                    outcome("Describe operating systems", 2, Some("Use the command line of an operating system"), "partly"),
                    outcome("Describe computer networks and the Internet", 2, None, "gap"),
                ],
                "content": [
                    topic("Data representation: numbers, text and images", 1, Some("Binary numbers, two's complement and character encodings"), "covered"),
                    topic("Programming in Python: control flow, functions, data structures", 1, Some("Programming in Java: control flow, methods, arrays and collections"), "covered"),
                    topic("Sorting and searching algorithms", 1, Some("Sorting, searching and complexity of simple algorithms"), "covered"),
                    topic("Operating systems: processes, files and the shell", 2, Some("Working at the command line"), "partly"),
                    topic("Computer networks and the Internet", 2, None, "gap"),
                ],
                "notes": [{ "label": "Language", "value": "Python vs Java" }],
            },
            {
                "code": "IB440C", "name": "Programmering 2",
                "plan_version": "HT2026", "plan_language": "sv", "plan_url": plan_url("IB440C"),
                "dsv_credits": 7.5, "dsv_level": "G2F",
                "modules": [module("PR2T", "Tentamen", 4.0), module("PR2I", "Inlämningsuppgift", 3.5)],
                "external_file": "DD1337_kursplan.pdf", "external_url": null,
                "external_credits": 7.5, "external_level": "G1N",
                "credits_match": "match", "level_match": "differs",
                "verdict": "none",
                "verdict_reason": "IB440C builds on a first programming course; DD1337 is that first course.",
                "overlap_note": "Shared topic area only (1 of 4 outcomes)",
                "overlap_percent": { "low": 10, "high": 20 },
                "overlap_credits": 1.0,
                "outcomes": [
                    outcome("Write programs with a graphical user interface", 1, None, "gap"),
                    outcome("Use collection classes from the standard library", 1, Some("Use lists and dictionaries"), "partly"),
                ],
                "content": [
                    topic("Graphical user interfaces with JavaFX", 1, None, "gap"),
                    topic("The collection framework: lists, maps and sets", 1, Some("Lists and dictionaries"), "partly"),
                    topic("Unit testing and debugging", 2, None, "gap"),
                ],
                "notes": [],
            },
        ],
        "ruled_out": [{ "code": "IB138N", "name": "Grundläggande programmering", "reason": "Covers the same ground as IB130N's programming part only." }],
        "rules": [
            {
                "point": "Prior education is credited unless there is a substantial difference between the knowledge and skills it gave and those the DSV course requires.",
                "document": "Regler och handläggningsordning för tillgodoräknande",
                "url": rule, "page": 2,
            },
            {
                "point": "The assessment compares learning outcomes, not course names or credits alone, and may credit part of a course.",
                "document": "Regler och handläggningsordning för tillgodoräknande",
                "url": rule, "page": 3,
            },
        ],
        "searched": 3,
    })
}

/// Daily owner cap handed to `seed-teacher`, in cents. Their seeded
/// spend lands around two thirds of it, which is enough for the portal
/// to render a limit and a progress bar without a dev session tripping
/// the cap while clicking around.
const SEED_TEACHER_DAILY_CAP_CENTS: i64 = 200;

/// How far back the synthetic ledger goes.
const USAGE_WINDOW_DAYS: i64 = 35;

/// The model most of the ledger runs on. Seeded enabled + priced by the
/// `chat_models` migration, so the on-read cost join always resolves.
const USAGE_MODEL: (&str, &str) = ("gpt-oss-120b", "cerebras");

/// A stretch of history on a second, differently-billed provider. Only
/// ever referenced by ledger rows, never set as a course's model, so no
/// dev course points at a provider whose key isn't in the shell.
const USAGE_ALT_MODEL: (&str, &str) = ("gpt-4o-mini", "openai");

/// One course's slice of the synthetic ledger.
struct UsagePlan {
    course_id: Uuid,
    /// Who chats in this course; the ledger is per student per day.
    students: Vec<Uuid>,
    /// Roughly what one student burns on a normal day, before the
    /// per-day variation below.
    prompt_per_student: i64,
    completion_per_student: i64,
    /// Percent of the day's tokens attributed to the research phase.
    /// Non-zero only for the tool-use course, matching what the real
    /// chat path records.
    research_share: i64,
    /// Days-ago threshold at or beyond which this course's rows are
    /// attributed to [`USAGE_ALT_MODEL`] instead.
    alt_model_from_day: Option<i64>,
    /// Days-ago range the course was actually running. Everything
    /// current spans the whole window; the archived offering stops
    /// partway back.
    days: std::ops::Range<i64>,
}

/// Registers the alternate provider's model in the catalog so ledger
/// rows priced against it resolve. Inserted *disabled*: it exists to be
/// priced, not to be selectable in a course whose provider key the dev
/// shell doesn't have.
#[derive(serde::Deserialize)]
struct FigureFixtures {
    figures: Vec<FigureFixture>,
}

#[derive(serde::Deserialize)]
struct FigureFixture {
    image: String,
    page_number: i32,
    bbox: Vec<f32>,
    caption: String,
    context: String,
    visual_vector: Vec<f32>,
}

/// Write the fixture crops into the document's asset directory and insert
/// one page and one figure per fixture, as an accepted worker result
/// would. Figures cascade with the document, and their files go with the
/// course directory, so the wipe needs nothing extra for them here.
async fn seed_figures(
    state: &AppState,
    course_id: Uuid,
    document_id: Uuid,
) -> Result<Vec<Uuid>, AppError> {
    use minerva_db::queries::visual_extraction::{self as queue, NewFigure, NewPage};

    let fixtures: FigureFixtures = serde_json::from_str(FIXTURE_FIGURES_JSON)
        .map_err(|e| AppError::Internal(format!("figure fixtures: {e}")))?;
    let version_dir = "seed";
    let dir = format!(
        "{}/{version_dir}/figures",
        minerva_pipeline::figures::assets_dir(&state.config.docs_path, course_id, document_id)
    );
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| AppError::Internal(format!("figure fixture dir: {e}")))?;
    for (name, bytes) in FIXTURE_FIGURE_IMAGES {
        tokio::fs::write(format!("{dir}/{name}"), bytes)
            .await
            .map_err(|e| AppError::Internal(format!("figure fixture write: {e}")))?;
    }

    let blocks: Vec<serde_json::Value> = fixtures
        .figures
        .iter()
        .map(|f| serde_json::json!([{ "label": "image", "boxes": [f.bbox], "text": "" }]))
        .collect();
    let paths: Vec<String> = fixtures
        .figures
        .iter()
        .map(|f| format!("{version_dir}/figures/{}", f.image))
        .collect();
    let pages: Vec<NewPage> = fixtures
        .figures
        .iter()
        .enumerate()
        .map(|(position, f)| NewPage {
            position: position as i32,
            page_number: Some(f.page_number),
            start_seconds: None,
            end_seconds: None,
            image_path: None,
            blocks: &blocks[position],
            text: &f.context,
        })
        .collect();
    let figures: Vec<NewFigure> = fixtures
        .figures
        .iter()
        .enumerate()
        .map(|(position, f)| NewFigure {
            page_position: position as i32,
            bbox: &f.bbox,
            image_path: &paths[position],
            caption: Some(&f.caption),
            context: &f.context,
            visual_model: minerva_pipeline::figures::VISUAL_MODEL,
            visual_vector: &f.visual_vector,
        })
        .collect();

    let mut tx = state.db.begin().await?;
    queue::replace_layout_in(&mut tx, document_id, course_id, &pages, &figures).await?;
    tx.commit().await?;
    // The fixtures are reviewed screenshots without people, so they skip
    // the CLIP screen and local dev needs no CLIP model.
    sqlx::query!(
        "UPDATE document_figures SET shows_person = FALSE WHERE document_id = $1",
        document_id,
    )
    .execute(&state.db)
    .await?;
    let ids = sqlx::query_scalar!(
        "SELECT id FROM document_figures WHERE document_id = $1 ORDER BY page_position",
        document_id,
    )
    .fetch_all(&state.db)
    .await?;
    // Reviewed fixture captions describe the actual screenshots. Seed the
    // independent description cache so local retrieval needs no provider call.
    for (id, fixture) in ids.iter().zip(&fixtures.figures) {
        sqlx::query!(
            r#"INSERT INTO figure_descriptions
                (figure_id, model, version, description, caption, is_decorative, described_at)
               VALUES ($1, 'seed-fixture', $2, $3, $3, FALSE, NOW())"#,
            id,
            minerva_app_core::figure_descriptions::VERSION,
            fixture.caption,
        )
        .execute(&state.db)
        .await?;
    }
    Ok(ids)
}

async fn seed_alt_chat_model(state: &AppState) -> Result<(), AppError> {
    let (model, provider) = USAGE_ALT_MODEL;
    sqlx::query!(
        r#"INSERT INTO chat_models
               (model, provider, display_name, enabled,
                input_usd_per_mtok, output_usd_per_mtok)
           VALUES ($1, $2, $3, FALSE, 0.15, 0.60)
           ON CONFLICT (model) DO NOTHING"#,
        model,
        provider,
        "GPT-4o mini (seed fixture)",
    )
    .execute(&state.db)
    .await?;
    track_composite(state, "chat_models", model).await?;
    Ok(())
}

/// Timing samples for the default chat model over the last week, so the
/// teacher's model picker shows its speed in dev. Deterministic, roughly
/// what Cerebras serves gpt-oss-120b at: a second or two to the first
/// token, a couple of thousand tokens a second after it.
async fn seed_chat_model_latency(state: &AppState) -> Result<(), AppError> {
    let (model, provider) = USAGE_MODEL;
    let ids = sqlx::query_scalar!(
        r#"INSERT INTO chat_model_latency
               (model, provider, recorded_at, ttft_ms, decode_ms, output_tokens, prompt_tokens)
           SELECT $1, $2,
                  now() - make_interval(hours => i * 4),
                  600 + (i * 137) % 1400,
                  300 + (i * 89) % 500,
                  (300 + (i * 89) % 500) * (1800 + (i * 53) % 700) / 1000,
                  4000 + (i * 311) % 6000
           FROM generate_series(1, 40) AS i
           RETURNING id"#,
        model,
        provider,
    )
    .fetch_all(&state.db)
    .await?;
    for id in ids {
        track_composite(state, "chat_model_latency", &id.to_string()).await?;
    }
    Ok(())
}

/// Writes the student-chat ledger: one row per (student, course, day,
/// model) over [`USAGE_WINDOW_DAYS`], weekdays only.
///
/// The shape is deterministic rather than random so two runs of the
/// seeder produce the same dashboard: the per-day variation is a
/// function of the day offset and the student's position in the plan.
/// Today is scaled up, so the "spend today" card (the one the cap is
/// enforced against) is never a rounding-error next to the window.
async fn seed_usage_ledger(state: &AppState, plans: &[UsagePlan]) -> Result<usize, AppError> {
    let today = chrono::Utc::now().date_naive();
    let mut rows = 0usize;

    for plan in plans {
        for day in plan.days.clone() {
            let date = today - chrono::Duration::days(day);
            // Weekends stay empty: a flat ledger reads as fake, and the
            // gaps exercise the daily table's missing-day handling.
            // Today is the exception, weekend or not - it is the figure
            // the owner cap is enforced against, so a seeder that
            // leaves it at zero half the time is useless for looking at
            // the spend view.
            if day != 0
                && matches!(
                    chrono::Datelike::weekday(&date),
                    chrono::Weekday::Sat | chrono::Weekday::Sun
                )
            {
                continue;
            }
            let (model, provider) = match plan.alt_model_from_day {
                Some(threshold) if day >= threshold => USAGE_ALT_MODEL,
                _ => USAGE_MODEL,
            };
            for (index, student) in plan.students.iter().enumerate() {
                // 60-130% of the plan's baseline, and a busy day today
                // so the cap-facing figure is worth looking at.
                let variation = 60 + ((day * 7 + index as i64 * 23) % 71);
                let scale = if day == 0 { variation * 3 } else { variation };
                let prompt = plan.prompt_per_student * scale / 100;
                let completion = plan.completion_per_student * scale / 100;
                let requests = 4 + (scale / 25);
                let research_prompt = prompt * plan.research_share / 100;
                let research_completion = completion * plan.research_share / 100;

                let id = Uuid::new_v4();
                sqlx::query!(
                    r#"INSERT INTO usage_daily
                           (id, user_id, workspace_id, date, model, provider,
                            prompt_tokens, completion_tokens, embedding_tokens,
                            research_prompt_tokens, research_completion_tokens,
                            request_count)
                       VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 0, $9, $10, $11)
                       ON CONFLICT (user_id, workspace_id, date, model) DO NOTHING"#,
                    id,
                    student,
                    plan.course_id,
                    date,
                    model,
                    provider,
                    prompt,
                    completion,
                    research_prompt,
                    research_completion,
                    requests as i32,
                )
                .execute(&state.db)
                .await?;
                track(state, "usage_daily", id).await?;
                rows += 1;
            }
        }
    }
    Ok(rows)
}

/// Writes the pipeline ledger: the ingest burst when a course was first
/// indexed, plus the steady classification / linker cost since. This is
/// the spend a teacher has no student to attribute, and it counts
/// against the owner cap just the same, so the portal has to show it.
async fn seed_pipeline_ledger(state: &AppState, courses: &[Uuid]) -> Result<usize, AppError> {
    let mut rows = 0usize;
    for course_id in courses {
        for (days_ago, category, calls, prompt, completion) in [
            // Indexing burst five weeks back, when the course was set up.
            (33_i64, "classification", 14_i64, 38_000_i64, 2_400_i64),
            (33, "kg_extraction", 9, 52_000, 6_100),
            // Steady state since, including today.
            (12, "kg_linker", 4, 21_000, 1_800),
            (5, "classification", 3, 18_000, 1_200),
            (0, "aegis_guard", 6, 9_400, 700),
        ] {
            for call in 0..calls {
                let id = Uuid::new_v4();
                sqlx::query!(
                    r#"INSERT INTO workspace_token_usage
                           (id, workspace_id, category, model, prompt_tokens,
                            completion_tokens, created_at)
                       VALUES ($1, $2, $3, $4, $5, $6,
                               NOW() - ($7 || ' days')::interval
                                     + ($8 || ' minutes')::interval)"#,
                    id,
                    course_id,
                    category,
                    USAGE_MODEL.0,
                    prompt as i32,
                    completion as i32,
                    days_ago.to_string(),
                    (call * 7).to_string(),
                )
                .execute(&state.db)
                .await?;
                track(state, "workspace_token_usage", id).await?;
                rows += 1;
            }
        }
    }
    Ok(rows)
}

/// One recorded roster sync run: (days ago, status, error, warning, added,
/// removed).
type SeedSyncRun = (
    i64,
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
    Option<i32>,
    Option<i32>,
);

const SEED_SYNC_SCOPE_WARNING: &str = "12 of the 58 active member(s) in this roster were skipped because their identity is outside this platform's allowed eppn domains (su.se). They are not course members in Minerva until they launch the tool with an in-scope identity, or the platform's eppn scope is widened.";

/// A site-level Moodle platform with three linked courses, so the LTI tab
/// has roster sync to show in each of its states: healthy with a history
/// that includes a failure and its recovery, syncing with a standing
/// warning, and switched off. The platform points at a host that does not
/// resolve; a dev stack left running past the sync interval records one
/// failed run on the two enabled links.
async fn seed_lti_roster_sync(
    state: &AppState,
    admin_id: Uuid,
    healthy: Uuid,
    warned: Uuid,
    switched_off: Uuid,
) -> Result<(), AppError> {
    const BASE: &str = "https://moodle.seed.invalid";
    let platform_id = Uuid::new_v4();
    sqlx::query!(
        r#"INSERT INTO lti_platforms
               (id, name, issuer, client_id, auth_login_url, auth_token_url,
                platform_jwks_url, created_by, allowed_eppn_domains, activated_at)
           VALUES ($1, 'Seed Moodle', $2, 'seed-client', $3, $4, $5, $6, $7, NOW())"#,
        platform_id,
        BASE,
        format!("{BASE}/mod/lti/auth.php"),
        format!("{BASE}/mod/lti/token.php"),
        format!("{BASE}/mod/lti/certs.php"),
        admin_id,
        &["su.se".to_string()],
    )
    .execute(&state.db)
    .await?;
    track(state, "lti_platforms", platform_id).await?;

    let links: [(Uuid, &str, &str, bool, &[SeedSyncRun]); 3] = [
        (
            healthy,
            "PROG1",
            "Programmering 1",
            true,
            &[
                (34, "ok", None, None, Some(142), Some(0)),
                (20, "ok", None, None, Some(6), Some(2)),
                (
                    9,
                    "error",
                    Some("token endpoint https://moodle.seed.invalid/mod/lti/token.php returned 503 Service Unavailable: "),
                    None,
                    None,
                    None,
                ),
                (8, "ok", None, None, Some(0), Some(0)),
                (3, "ok", None, None, Some(1), Some(4)),
            ],
        ),
        (
            warned,
            "ALGO2",
            "Algoritmer och datastrukturer",
            true,
            &[
                (30, "ok", None, None, Some(46), Some(0)),
                (11, "ok", None, Some(SEED_SYNC_SCOPE_WARNING), Some(0), Some(0)),
                (2, "ok", None, Some(SEED_SYNC_SCOPE_WARNING), Some(3), Some(1)),
            ],
        ),
        (
            switched_off,
            "WEBB1",
            "Webbutveckling",
            false,
            &[(28, "ok", None, None, Some(31), Some(0))],
        ),
    ];

    for (n, (course_id, label, title, sync_enabled, runs)) in links.into_iter().enumerate() {
        let context_id = (n + 2).to_string();
        minerva_db::queries::lti::create_binding(
            &state.db,
            Uuid::new_v4(),
            &minerva_db::queries::lti::CreateBinding {
                platform_id,
                context_id: &context_id,
                context_label: Some(label),
                context_title: Some(title),
                course_id,
                created_by: admin_id,
            },
        )
        .await?;
        let ctx = minerva_db::queries::lti_nrps::upsert_context(
            &state.db,
            Uuid::new_v4(),
            minerva_db::queries::lti_nrps::NrpsSource::Platform(platform_id),
            &context_id,
            course_id,
            &format!(
                "{BASE}/mod/lti/services.php/CourseSection/{context_id}/bindings/1/memberships"
            ),
            Some(sync_enabled),
        )
        .await?;

        for (days_ago, status, error, warning, added, removed) in runs {
            sqlx::query!(
                r#"INSERT INTO lti_nrps_sync_runs
                       (id, nrps_context_id, ran_at, status, error, warning, added, removed)
                   VALUES ($1, $2, NOW() - ($3 || ' days')::interval, $4, $5, $6, $7, $8)"#,
                Uuid::new_v4(),
                ctx.id,
                days_ago.to_string(),
                *status,
                *error,
                *warning,
                *added,
                *removed,
            )
            .execute(&state.db)
            .await?;
        }

        // The `last_sync_*` columns describe the newest run, which for an
        // enabled link is a clean no-op a few minutes old (not in the
        // history, and recent enough that the scheduler leaves it alone).
        let (_, _, _, last_warning, _, _) = runs[runs.len() - 1];
        let last_run_age = if sync_enabled {
            "20 minutes"
        } else {
            "28 days"
        };
        sqlx::query!(
            r#"UPDATE lti_nrps_contexts
               SET last_sync_at = NOW() - $2::text::interval,
                   last_sync_status = 'ok',
                   last_sync_warning = $3,
                   last_sync_added = $4,
                   last_sync_removed = 0
               WHERE id = $1"#,
            ctx.id,
            last_run_age,
            last_warning,
            if sync_enabled { 0 } else { 31 },
        )
        .execute(&state.db)
        .await?;
    }
    Ok(())
}

/// Inserts (idempotently via `find_or_create_by_eppn`) a seed user and
/// records the row in the registry. Returns the user's id.
async fn upsert_seed_user(
    state: &AppState,
    eppn: &str,
    display_name: &str,
    role: &str,
) -> Result<Uuid, AppError> {
    let (row, _created) = minerva_db::queries::users::find_or_create_by_eppn(
        &state.db,
        eppn,
        Some(display_name),
        role,
        // Unlimited owner-cap for seed users so an over-zealous test
        // session doesn't hit the per-owner ceiling mid-demo.
        rust_decimal::Decimal::ZERO,
    )
    .await?;
    // Force-set the role even when the row already existed (e.g. an
    // earlier seed run that picked a different role and the user has
    // since been demoted). The registry tags this row so re-running
    // the seeder will roll the value forward.
    if row.role != role {
        let _ = minerva_db::queries::users::update_role(&state.db, row.id, role).await?;
    }
    track(state, "users", row.id).await?;
    Ok(row.id)
}

/// Course config the seeder cares about. Everything else stays at the
/// SQL column defaults (model = gpt-oss-120b, temperature 0.3, etc.).
struct SeedCourse<'a> {
    name: &'a str,
    description: Option<&'a str>,
    owner_id: Uuid,
    strategy: &'a str,
    tool_use_enabled: bool,
    /// Free-text term label. Everything current sits in VT2026; the one
    /// archived fixture carries the term it actually ran in.
    semester_label: &'a str,
    /// Archived (`active = false`) right after creation, so the fixture
    /// set covers the "previous term, still holds spend" case the
    /// course lists and the teacher spend view both have to handle.
    archived: bool,
    /// Per-student-per-day cap in cents. 0 = unlimited, which is what
    /// most fixture courses use so a dev session can't spend itself out
    /// of a course; one course carries a real cap so the per-student
    /// column has something other than "unlimited" in it.
    student_cap_cents: i64,
}

/// Inserts a course with the requested config and registers the row.
/// Two steps because `courses::create` doesn't accept strategy /
/// tool_use_enabled / embedding overrides; we set those via `update`
/// immediately after creation. The brief window between is harmless -
/// the course is unreachable to anyone outside this function until
/// `track` records it.
async fn create_seed_course(state: &AppState, config: SeedCourse<'_>) -> Result<Uuid, AppError> {
    let course_id = Uuid::new_v4();
    let _row = minerva_db::queries::workspaces::create_course(
        &state.db,
        course_id,
        &minerva_db::queries::workspaces::CreateWorkspace {
            kind: minerva_core::models::WorkspaceKind::Course.as_str(),
            name: config.name.to_string(),
            description: config.description.map(|s| s.to_string()),
            owner_id: config.owner_id,
            daily_cost_limit_usd: rust_decimal::Decimal::new(config.student_cap_cents, 2),
            // Seed courses keep the migration's per-conversation
            // ceilings so a dev can exercise the nudge / block flow
            // without hand-editing the course first.
            conversation_soft_token_limit: None,
            conversation_hard_token_limit: None,
            // Seed leaves the AI knobs at SQL DEFAULT; the immediate
            // `update()` below overrides each seed course's policy
            // (model, strategy, tool_use, etc.) explicitly.
            model: None,
            temperature: None,
            context_ratio: None,
            max_chunks: None,
            min_score: None,
            strategy: None,
            tool_use_enabled: None,
            embedding_provider: None,
            embedding_model: None,
            reranker_model: None,
            system_prompt: None,
        },
        // Dev seed predates the per-semester grouping; give every
        // seeded course an explicit label so the home page renders real
        // term headers instead of an Ad-hoc bucket.
        Some(config.semester_label),
    )
    .await?;
    track(state, "courses", course_id).await?;

    minerva_db::queries::workspaces::update(
        &state.db,
        course_id,
        &minerva_db::queries::workspaces::UpdateWorkspace {
            name: None,
            description: None,
            context_ratio: None,
            temperature: None,
            model: None,
            system_prompt: None,
            max_chunks: None,
            min_score: None,
            strategy: Some(config.strategy.to_string()),
            tool_use_enabled: Some(config.tool_use_enabled),
            // Pin to local fastembed so the worker can embed without
            // an OPENAI_API_KEY in the dev shell. all-MiniLM-L6-v2 is
            // the smallest of the local options (384-dim, ~25 MB).
            embedding_provider: Some("local".to_string()),
            embedding_model: Some("sentence-transformers/all-MiniLM-L6-v2".to_string()),
            // Leave the re-ranker at the catalog default (multilingual);
            // None = no change from the row's SQL DEFAULT.
            reranker_model: None,
            daily_cost_limit_usd: None,
            conversation_soft_token_limit: None,
            conversation_hard_token_limit: None,
        },
    )
    .await?;

    if config.archived {
        minerva_db::queries::workspaces::archive(&state.db, course_id).await?;
    }

    Ok(course_id)
}

/// Record a single-UUID-PK row in the registry. Used by every helper
/// above to tag rows for the next wipe.
async fn track(state: &AppState, table: &str, pk: Uuid) -> Result<(), AppError> {
    sqlx::query!(
        "INSERT INTO seeds (table_name, pk) VALUES ($1, $2)
         ON CONFLICT (table_name, pk) DO NOTHING",
        table,
        pk.to_string(),
    )
    .execute(&state.db)
    .await?;
    Ok(())
}

/// Record a row whose primary key is a composite (e.g. `course_members`
/// PK is `(course_id, user_id)`). The caller is responsible for
/// formatting the composite into a stable string the wipe code knows
/// how to split.
async fn track_composite(state: &AppState, table: &str, pk: &str) -> Result<(), AppError> {
    sqlx::query!(
        "INSERT INTO seeds (table_name, pk) VALUES ($1, $2)
         ON CONFLICT (table_name, pk) DO NOTHING",
        table,
        pk,
    )
    .execute(&state.db)
    .await?;
    Ok(())
}

/// Destructive cleanup of every previous seed run. Walks the registry
/// in [`WIPE_TABLE_ORDER`] and deletes the rows it points at; before
/// `courses` go we also nuke the course's on-disk doc dir and Qdrant
/// collection so the next ingest cycle starts clean.
///
/// The seed registry rows themselves are removed last (per-table, in
/// the same step that deletes the underlying row) so a partial wipe
/// can be safely resumed by re-running.
async fn wipe(state: &AppState) -> Result<WipeReport, AppError> {
    let mut report = WipeReport::default();

    // Collect the course ids first so we can clean up bytes-on-disk +
    // Qdrant collections before the DB row goes (the row is what gives
    // us the course id; deleting it would lose the lookup).
    let course_ids: Vec<Uuid> = sqlx::query!("SELECT pk FROM seeds WHERE table_name = 'courses'",)
        .fetch_all(&state.db)
        .await?
        .into_iter()
        .filter_map(|r| Uuid::parse_str(&r.pk).ok())
        .collect();

    for course_id in &course_ids {
        // Remove the course's docs directory. `remove_dir_all` is a
        // no-op on a missing dir, so a manually-cleared filesystem
        // doesn't break the wipe.
        let dir = format!("{}/{}", state.config.docs_path, course_id);
        if tokio::fs::try_exists(&dir).await.unwrap_or(false) {
            if let Err(e) = tokio::fs::remove_dir_all(&dir).await {
                tracing::warn!("dev_seed: failed to remove docs dir {dir}: {e}");
            } else {
                report.course_dirs_removed += 1;
            }
        }

        // Look up the course's embedding_version so we can delete the
        // versioned Qdrant collection. If the row is already gone
        // (orphaned tag), we don't know the version and can't safely
        // delete a guessed collection name; skip silently.
        if let Ok(Some(row)) =
            minerva_db::queries::workspaces::find_by_id(&state.db, *course_id).await
        {
            let collection = if row.embedding_version <= 1 {
                format!("course_{course_id}")
            } else {
                format!("course_{course_id}_v{}", row.embedding_version)
            };
            let figures_collection = format!("{collection}_figures");
            if state
                .qdrant
                .delete_collection(&figures_collection)
                .await
                .is_ok()
            {
                report.qdrant_collections_removed += 1;
            }
            let _ = state
                .qdrant
                .delete_points(
                    qdrant_client::qdrant::DeletePointsBuilder::new(
                        minerva_pipeline::figures::COLLECTION,
                    )
                    .points(qdrant_client::qdrant::Filter::must([
                        qdrant_client::qdrant::Condition::matches(
                            "course_id",
                            course_id.to_string(),
                        ),
                    ]))
                    .wait(true),
                )
                .await;
            match state.qdrant.delete_collection(&collection).await {
                Ok(_) => report.qdrant_collections_removed += 1,
                Err(e) => {
                    // 404 on the collection is normal (worker hadn't
                    // gotten round to creating it before the wipe);
                    // log as info, not warn.
                    tracing::info!(
                        "dev_seed: qdrant delete_collection({collection}) returned: {e}",
                    );
                }
            }
        }
    }

    // A conversation started by hand inside a seeded course (or as a
    // seeded user) is not in the registry, but both
    // `conversations.course_id` and `.user_id` are NO ACTION, so such a
    // row blocks the course / user delete below and fails the whole
    // reseed with a foreign-key violation. It cannot outlive its course
    // anyway, so clear it here; `messages` cascades from it. The
    // developer's own rows in non-seeded courses are untouched.
    let orphan_conversations = sqlx::query!(
        r#"DELETE FROM conversations
            WHERE workspace_id = ANY($1)
               OR user_id IN (SELECT pk::uuid FROM seeds WHERE table_name = 'users')"#,
        &course_ids,
    )
    .execute(&state.db)
    .await?
    .rows_affected();

    // Walk the registry table-by-table. Each step deletes the target
    // rows by id-set, then removes the matching `seeds` rows. We split
    // the per-table queries by composite vs UUID so the SQL stays
    // straightforward.
    for table in WIPE_TABLE_ORDER {
        let pks: Vec<String> =
            sqlx::query_scalar!("SELECT pk FROM seeds WHERE table_name = $1", *table,)
                .fetch_all(&state.db)
                .await?;
        if pks.is_empty() {
            continue;
        }

        let deleted = match *table {
            "messages" => delete_by_uuid_pk(&state.db, "messages", &pks).await?,
            "conversations" => delete_by_uuid_pk(&state.db, "conversations", &pks).await?,
            "documents" => delete_by_uuid_pk(&state.db, "documents", &pks).await?,
            "usage_daily" => delete_by_uuid_pk(&state.db, "usage_daily", &pks).await?,
            "workspace_token_usage" => {
                delete_by_uuid_pk(&state.db, "workspace_token_usage", &pks).await?
            }
            "chat_model_latency" => {
                let ids: Vec<i64> = pks.iter().filter_map(|p| p.parse().ok()).collect();
                sqlx::query!("DELETE FROM chat_model_latency WHERE id = ANY($1)", &ids)
                    .execute(&state.db)
                    .await?
                    .rows_affected()
            }
            "chat_models" => delete_chat_models(&state.db, &pks).await?,
            "course_members" => delete_course_members(&state.db, &pks).await?,
            "external_auth_invites" => {
                delete_by_uuid_pk(&state.db, "external_auth_invites", &pks).await?
            }
            "lti_platforms" => delete_by_uuid_pk(&state.db, "lti_platforms", &pks).await?,
            "courses" => delete_by_uuid_pk(&state.db, "courses", &pks).await?,
            "syllabus_plans" => {
                sqlx::query!("DELETE FROM syllabus_plans WHERE code = ANY($1)", &pks)
                    .execute(&state.db)
                    .await?
                    .rows_affected()
            }
            "rulebook_pages" => {
                sqlx::query!("DELETE FROM rulebook_pages WHERE url = ANY($1)", &pks)
                    .execute(&state.db)
                    .await?
                    .rows_affected()
            }
            "users" => delete_by_uuid_pk(&state.db, "users", &pks).await?,
            other => {
                tracing::warn!("dev_seed: unknown table in WIPE_TABLE_ORDER: {other}");
                0
            }
        };

        // Drop the registry tags now that the underlying rows are gone
        // (or never existed). Doing this per-table keeps a partial
        // wipe resumable - if a later step fails, the registry only
        // remembers what we haven't gotten to yet.
        sqlx::query!("DELETE FROM seeds WHERE table_name = $1", *table,)
            .execute(&state.db)
            .await?;

        match *table {
            "messages" => report.messages = deleted,
            "conversations" => report.conversations = deleted,
            "documents" => report.documents = deleted,
            "usage_daily" => report.usage_rows = deleted,
            "workspace_token_usage" => report.pipeline_usage_rows = deleted,
            "course_members" => report.course_members = deleted,
            "external_auth_invites" => report.external_invites = deleted,
            "courses" => report.courses = deleted,
            "users" => report.users = deleted,
            _ => {}
        }
    }

    // Registry-tagged conversations are counted by the loop; fold in the
    // untagged ones removed above so the report matches what went away.
    report.conversations += orphan_conversations;

    Ok(report)
}

/// `DELETE FROM <table> WHERE id::TEXT = ANY($1)` with the table name
/// validated against the allow-list above (no user-controlled input).
/// We cast `id` to TEXT rather than parsing every pk into a UUID array
/// up front so a stray non-UUID tag (future composite-key table, hand-
/// edited row) just produces zero matches instead of an outright error.
async fn delete_by_uuid_pk(
    db: &sqlx::PgPool,
    table: &str,
    pks: &[String],
) -> Result<u64, sqlx::Error> {
    // Pre-filter to parseable UUIDs so the cast in SQL never fails on
    // a malformed tag. Composite-PK tables wouldn't appear here
    // (they're routed to their own helper above), but a corrupted
    // registry row would still get caught.
    let uuids: HashSet<Uuid> = pks.iter().filter_map(|p| Uuid::parse_str(p).ok()).collect();
    if uuids.is_empty() {
        return Ok(0);
    }
    let uuid_vec: Vec<Uuid> = uuids.into_iter().collect();
    let sql: &'static str = match table {
        "messages" => "DELETE FROM messages WHERE id = ANY($1)",
        "conversations" => "DELETE FROM conversations WHERE id = ANY($1)",
        "documents" => "DELETE FROM documents WHERE id = ANY($1)",
        "usage_daily" => "DELETE FROM usage_daily WHERE id = ANY($1)",
        "workspace_token_usage" => "DELETE FROM workspace_token_usage WHERE id = ANY($1)",
        "external_auth_invites" => "DELETE FROM external_auth_invites WHERE id = ANY($1)",
        "lti_platforms" => "DELETE FROM lti_platforms WHERE id = ANY($1)",
        "courses" => "DELETE FROM workspaces WHERE id = ANY($1)",
        "users" => "DELETE FROM users WHERE id = ANY($1)",
        other => {
            return Err(sqlx::Error::InvalidArgument(format!(
                "dev_seed: table {other} is not in the UUID-pk allow-list"
            )));
        }
    };
    let result = sqlx::query(sql).bind(&uuid_vec).execute(db).await?;
    Ok(result.rows_affected())
}

/// Text-PK delete for `chat_models`. The seeder only ever adds the one
/// fixture model; a hand-added catalog row is untagged and survives.
async fn delete_chat_models(db: &sqlx::PgPool, pks: &[String]) -> Result<u64, sqlx::Error> {
    let result = sqlx::query!("DELETE FROM chat_models WHERE model = ANY($1)", pks)
        .execute(db)
        .await?;
    Ok(result.rows_affected())
}

/// Composite-PK delete for `course_members`. Each tag is
/// `course_id:user_id`; we parse both halves and shove them through a
/// single VALUES list rather than firing one DELETE per row.
async fn delete_course_members(db: &sqlx::PgPool, pks: &[String]) -> Result<u64, sqlx::Error> {
    let mut course_ids: Vec<Uuid> = Vec::with_capacity(pks.len());
    let mut user_ids: Vec<Uuid> = Vec::with_capacity(pks.len());
    for pk in pks {
        let Some((c, u)) = pk.split_once(':') else {
            continue;
        };
        let (Ok(c), Ok(u)) = (Uuid::parse_str(c), Uuid::parse_str(u)) else {
            continue;
        };
        course_ids.push(c);
        user_ids.push(u);
    }
    if course_ids.is_empty() {
        return Ok(0);
    }
    let result = sqlx::query!(
        "DELETE FROM workspace_members
         WHERE (workspace_id, user_id) IN (
             SELECT * FROM UNNEST($1::UUID[], $2::UUID[])
         )",
        &course_ids,
        &user_ids,
    )
    .execute(db)
    .await?;
    Ok(result.rows_affected())
}

// -----------------------------------------------------------------
// Fixture document bodies. Short on purpose: the worker's embedding
// step scales linearly with chunk count and dev-stack embedding
// throughput is a small fraction of prod (single CPU worker, no
// batching warmup), so keeping each doc under ~800 chars means a
// fresh seed run finishes embedding in seconds rather than minutes.
// -----------------------------------------------------------------

/// Figures extracted from `docs/teacher-guide/teacher-guide.pdf` by the
/// Olympus worker, with their CLIP vectors; see `fixtures/figures/`.
const FIXTURE_FIGURES_JSON: &str = include_str!("../fixtures/figures/figures.json");
const FIXTURE_FIGURE_IMAGES: &[(&str, &[u8])] = &[
    ("0.jpg", include_bytes!("../fixtures/figures/0.jpg")),
    ("1.jpg", include_bytes!("../fixtures/figures/1.jpg")),
    ("2.jpg", include_bytes!("../fixtures/figures/2.jpg")),
    ("3.jpg", include_bytes!("../fixtures/figures/3.jpg")),
];

const FIXTURE_DOC_TEACHER_GUIDE: &str = "Minerva teacher guide - Adding Minerva to Moodle

1. Activate the tool. Under Course -> More -> LTI External tools, turn on Minerva and show it in the activity chooser.
2. Add the activity. Turn editing on, add an activity, and pick Minerva from the activity chooser; it carries the Minerva logo.
3. Open it once and pick the course. The Minerva activity is now in your course; the first launch asks which Minerva course to link.
4. Students then use the same assistant embedded inside the Moodle activity.
";

const FIXTURE_DOC_INTRO: &str = "Intro Programming - Syllabus

This course introduces the fundamentals of programming using Python.
We meet twice a week for ten weeks. Each week has a short reading,
one programming assignment, and a quiz.

Grading: 50% assignments, 30% final project, 20% quizzes. Late
submissions lose 10 percent per day, capped at 50 percent off.
Resubmissions are allowed up to one week after the original deadline.

Office hours: Tuesdays 14-16 and Thursdays 10-12, in the lab on
floor 4. Email the instructor at least 24 hours ahead for an
appointment outside those slots.

Required tools: a laptop running Python 3.11 or newer, VS Code with
the Python extension, and a GitHub account.
";

const FIXTURE_DOC_INTRO_WEEK1: &str = "Intro Programming - Week 1

Goals: install Python and VS Code, write your first script, learn
about variables, basic types (int, float, str, bool), and how to
read user input.

Reading: chapter 1 of the course book (linked on the LMS).

Assignment: write a script that asks the user for their birth year,
computes their current age, and prints a friendly greeting. Submit
by Friday week 2 at 23:59. The submission goes through the LMS;
make sure the file is named `greeting.py`.

Tip: if Python complains about not being installed, double-check
that you ticked 'Add to PATH' during the Windows installer. On
macOS you can `brew install python@3.11`.
";

const FIXTURE_DOC_ALGOS: &str = "Advanced Algorithms - Syllabus

A second-year course on algorithm design and analysis. We cover
asymptotic analysis, divide and conquer, greedy algorithms, dynamic
programming, graph algorithms (BFS, DFS, shortest paths, MSTs), and
an introduction to NP-completeness.

Week 1: asymptotic notation (O, Theta, Omega), the master theorem,
and divide-and-conquer recurrences (mergesort, Strassen, closest
pair).

Week 2: more divide and conquer plus a first look at randomised
algorithms (quickselect, randomised quicksort).

Grading: weekly problem sets (40%), a midterm (25%), and a final
exam (35%). Problem sets are due each Sunday at 23:59.
";

const FIXTURE_DOC_WEB: &str = "Web Development - Course Overview

This course covers full-stack web development with TypeScript on
both the client and server side. We use React with Tanstack Router
on the frontend and Hono on the backend, with PostgreSQL as the
primary data store.

Topics: HTTP fundamentals, REST vs RPC, authentication patterns
(sessions, JWTs, OAuth2), the React component model, routing,
state management, async data with Tanstack Query, and deploying
to a small Linux VM.

The course is taught in English. Assignments are individual; the
final project (weeks 8-10) may be done in pairs.
";

const FIXTURE_DOC_DB: &str = "Database Systems - Syllabus

An introduction to relational databases, SQL, schema design, and
the basics of query optimisation. Labs use PostgreSQL throughout.

Topics: ER modelling, normalisation (1NF through BCNF), SQL DDL
and DML, transactions and isolation levels, indexes (B-trees and
hash), query plans, and a first taste of NoSQL (key-value, document,
column-family).

Assessment: weekly lab exercises (50%), one design project (20%),
and a written exam (30%). The lab exercises must be demoed to a TA
in person; sign-up sheets are posted on the LMS each Monday.
";

/// Retrieval set for the one seeded turn that has sources. Shaped like
/// what the chunker actually stores: a `[Source: <filename>]` header
/// over a slab of document text. The first chunk is long enough to be
/// clamped in the sources panel, the second short enough not to be, and
/// the third is retrieved but never cited, so every state of the panel
/// has a fixture.
const FIXTURE_CHUNKS_INTRO: &[&str] = &[
    "[Source: intro-syllabus.txt]
Grading: 50% assignments, 30% final project, 20% quizzes. Late
submissions lose 10 percent per day, capped at 50 percent off. The cap
applies per assignment, not per course, and the deduction is computed
from the grade the submission would otherwise have received.

A submission is late from the minute after the deadline; the grader
uses the timestamp recorded by the submission system, not the file's
modification time. Extensions are granted only in advance and only by
the course responsible, who records them in the grading sheet.",
    "[Source: intro-syllabus.txt]
Resubmissions are allowed up to one week after the original deadline.",
    "[Source: intro-week1.txt]
Week 1 covers variables, expressions and control flow. Bring a laptop
with Python 3.11 or newer installed before the first lab.",
];
