use std::path::Path;
use teff_core::protocol::SessionId;
use teff_core::trace::collect::{Trace, collect};
use teff_store::Db;

pub const ROOT: &str = "/trace/project";

pub fn fixture() -> (tempfile::TempDir, Db) {
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::open(&tmp.path().join("teff.db")).unwrap();
    db.write(|tx| {
        for (id, parent, at) in [("root-session", None, 1000), ("child-session", Some("root-session"), 1200)] {
            tx.execute("INSERT INTO sessions (id,parent_id,role,model,mode,output_style,created_at,updated_at) VALUES (?1,?2,'worker','m','manual','efficient',?3,?3)", rusqlite::params![id,parent,at])?;
            tx.execute("INSERT INTO messages (id,session_id,turn,seq,role,content,created_at) VALUES (?1,?1,1,0,'user',?2,1000)", rusqlite::params![id,if parent.is_none() { "Inspect sources" } else { "Check the child" }])?;
        }
        for (id, turn, at, prefix) in [("root-session",1,1000,"a"),("root-session",2,2000,"b"),("child-session",1,1500,"c")] {
            tx.execute("INSERT INTO turn_state (session_id,turn,created_ms,role,mode,model,effort,output_style,plan_enforce,branch,prefix_sha,tools_sha,prefix_tokens,settings_sha) VALUES (?1,?2,?3,'worker','manual','m','low','efficient',1,'main',?4,'tools',20,'settings')", rusqlite::params![id,turn,at,prefix])?;
        }
        for (id, session, agent, input, output, read, write, reasoning, cost, at) in [
            ("u1","root-session",Some("worker"),100,20,30,5,7,0.25,1100),
            ("u2","child-session",None,50,10,10,0,2,0.125,1200),
        ] {
            tx.execute("INSERT INTO usage_log (id,session_id,turn,provider,model_requested,agent_type,input,output,cache_read,cache_write,reasoning,cost_usd,created_at) VALUES (?1,?2,1,'p','m',?3,?4,?5,?6,?7,?8,?9,?10)", rusqlite::params![id,session,agent,input,output,read,write,reasoning,cost,at])?;
        }
        for (id, session, status, approval, at) in [
            ("t1","root-session","ok","allow_once",1300), ("t2","root-session","failed","rule",1301),
            ("t3","root-session","denied","deny",1302), ("t4","child-session","ok","allow_always",1400),
            ("t5","child-session","cancelled","mode",1401),
        ] {
            tx.execute("INSERT INTO tool_calls (id,session_id,turn,tool,input,status,approval,exit_code,duration_ms,created_at) VALUES (?1,?2,1,'read',?3,?4,?5,0,10,?6)", rusqlite::params![id,session,r#"{"path":"src/lib.rs"}"#,status,approval,at])?;
        }
        tx.execute("INSERT INTO gate_decisions (id,session_id,turn,phase,attempt,verdict,weight,behaviour,hard,soft,missing,conflicts,evidence_refs,created_at) VALUES ('g','root-session',1,'plan',1,'no',0.5,'fill_gaps','[]','[]',?1,'[]','[]',1500)", [r#"["proof"]"#])?;
        for (id, session, use_no, decoded, tier, model, hash, latency, at) in [
            ("j1","root-session",1,"\"unknown\"","remote",Some("r"),Some("1234567890123456"),9,1600),
            ("j2","root-session",20,"\"yes\"","remote",Some("l"),None,3,1601),
            ("j3","child-session",21,"\"unknown\"","fallback",None,None,0,1602),
        ] {
            tx.execute("INSERT INTO laya_answers (id,session_id,use_no,card_sha,card,question,kind,options,probabilities,decoded,checkpoint,cached,judge,judge_model,context_sha,latency_ms,created_at) VALUES (?1,?2,?3,'hash','card','question','boolean','[]','[]',?4,'none',0,?5,?6,?7,?8,?9)", rusqlite::params![id,session,use_no,decoded,tier,model,hash,latency,at])?;
        }
        tx.execute("INSERT INTO agent_messages (session_id,from_agent,to_agent,kind,subject,body,decision,decided_by,default_applied,created_ms) VALUES ('root-session','child','root','deviation','Change','Use the local path','approve','user',1,1700)", [])?;
        tx.execute("INSERT INTO agent_messages (session_id,from_agent,to_agent,kind,subject,body,created_ms) VALUES ('child-session','child','root','progress','Update','Ready',1701)", [])?;
        tx.execute("INSERT INTO overrides (id,session_id,rule,action_hash,action,path,user_text,judge_answer,outcome,created_at) VALUES ('o','root-session','protected','hash','edit src/lib.rs','A','Proceed','yes','granted',1800)", [])?;
        tx.execute("INSERT INTO subagent_runs (agent_id,session_id,parent_session,turn,role,task_id,brief,brief_tokens,ok,started_at) VALUES ('child','child-session','root-session',1,'worker','task-1','Check sources',2,1,1200)", [])?;
        tx.execute("INSERT INTO turn_facts (id,session_id,turn,seq,kind,tool,paths,exit_code,created_at) VALUES ('f1','root-session',1,0,'tool','user_shell',?1,0,1900)", [r#"["src/lib.rs"]"#])?;
        tx.execute("INSERT INTO turn_facts (id,session_id,turn,seq,kind,tool,detail,created_at) VALUES ('f2','root-session',2,0,'hook','turn_stop',?1,2100)", [r#"{"reason":"repeated_failure","tool":"read","count":3}"#])?;
        tx.execute("INSERT INTO errors (id,session_id,kind,message,created_at) VALUES ('e','child-session','internal','request failed',2300)", [])?;
        Ok(())
    }).unwrap();
    (tmp, db)
}

pub fn trace(db: &Db) -> Trace {
    collect(db, &SessionId("root-session".into()), Path::new(ROOT)).unwrap()
}
