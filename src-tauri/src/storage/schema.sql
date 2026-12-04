-- The four small metadata tables keep their original names and value representations.
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE local_sources(path TEXT PRIMARY KEY, session_id TEXT NOT NULL);
CREATE TABLE profiles(id TEXT PRIMARY KEY, space TEXT, epoch TEXT, cursor TEXT, success INTEGER);
CREATE TABLE devices(profile TEXT NOT NULL, id TEXT NOT NULL, name TEXT NOT NULL, PRIMARY KEY(profile,id));

CREATE TABLE profile_key(pk INTEGER PRIMARY KEY, token TEXT NOT NULL UNIQUE);
CREATE TABLE device_key(pk INTEGER PRIMARY KEY, token TEXT NOT NULL UNIQUE);
CREATE TABLE usage_record(
    pk INTEGER PRIMARY KEY, wire BLOB NOT NULL UNIQUE CHECK(length(wire)=32),
    body TEXT, local INTEGER NOT NULL CHECK(local IN (0,1) AND (local=0 OR body IS NOT NULL))
);
CREATE INDEX local_records_by_pk ON usage_record(pk) WHERE local=1;
CREATE INDEX empty_payload_wire ON usage_record(wire) WHERE body IS NULL;
CREATE TABLE usage_source(
    profile INTEGER NOT NULL REFERENCES profile_key, device INTEGER NOT NULL REFERENCES device_key,
    record INTEGER NOT NULL REFERENCES usage_record, PRIMARY KEY(profile,device,record)
) WITHOUT ROWID;
CREATE INDEX usage_source_record ON usage_source(record,profile,device);
-- An acknowledgement or tier may legitimately outlive a cleared payload or arrive before it.
CREATE TABLE usage_ack(profile INTEGER NOT NULL REFERENCES profile_key, record INTEGER NOT NULL REFERENCES usage_record,
    PRIMARY KEY(profile,record)) WITHOUT ROWID;
CREATE INDEX usage_ack_record ON usage_ack(record);

CREATE TABLE sample(
    pk INTEGER PRIMARY KEY, stream INTEGER NOT NULL, digest BLOB NOT NULL,
    logical BLOB NOT NULL CHECK(length(logical)=32), at INTEGER NOT NULL, body TEXT NOT NULL,
    local INTEGER NOT NULL CHECK(local IN (0,1)), UNIQUE(stream,digest)
);
CREATE INDEX sample_logical ON sample(stream,logical);
CREATE INDEX sample_time ON sample(stream,at,logical);
CREATE INDEX sample_local ON sample(stream,logical) WHERE local=1;
CREATE TABLE sample_source(
    profile INTEGER NOT NULL REFERENCES profile_key, device INTEGER NOT NULL REFERENCES device_key,
    sample INTEGER NOT NULL REFERENCES sample, PRIMARY KEY(profile,device,sample)
) WITHOUT ROWID;
CREATE INDEX sample_source_record ON sample_source(sample,profile,device);
CREATE TABLE sample_ack(profile INTEGER NOT NULL REFERENCES profile_key, sample INTEGER NOT NULL REFERENCES sample,
    PRIMARY KEY(profile,sample)) WITHOUT ROWID;
CREATE INDEX sample_ack_record ON sample_ack(sample);

CREATE VIEW local_records(id,body) AS SELECT lower(hex(wire)),body FROM usage_record WHERE local=1;
CREATE VIEW remote_records(profile,device,id,body) AS SELECT p.token,d.token,lower(hex(r.wire)),r.body
    FROM usage_source s JOIN profile_key p ON p.pk=s.profile JOIN device_key d ON d.pk=s.device
    JOIN usage_record r ON r.pk=s.record;
CREATE VIEW acks(profile,id) AS SELECT p.token,lower(hex(r.wire)) FROM usage_ack a JOIN profile_key p ON p.pk=a.profile
    JOIN usage_record r ON r.pk=a.record;

CREATE TRIGGER local_records_insert INSTEAD OF INSERT ON local_records BEGIN
    INSERT INTO usage_record(wire,body,local) VALUES(unhex(NEW.id),NEW.body,1)
    ON CONFLICT(wire) DO UPDATE SET local=1,body=coalesce(body,excluded.body) WHERE local=0;
END;
CREATE TRIGGER remote_records_insert INSTEAD OF INSERT ON remote_records BEGIN
    INSERT OR IGNORE INTO profile_key(token) VALUES(NEW.profile);
    INSERT OR IGNORE INTO device_key(token) VALUES(NEW.device);
    INSERT INTO usage_record(wire,body,local) VALUES(unhex(NEW.id),NEW.body,0)
        ON CONFLICT(wire) DO UPDATE SET body=excluded.body WHERE body IS NULL;
    INSERT OR IGNORE INTO usage_source SELECT p.pk,d.pk,r.pk FROM profile_key p,device_key d,usage_record r
        WHERE p.token=NEW.profile AND d.token=NEW.device AND r.wire=unhex(NEW.id);
END;
CREATE TRIGGER acks_insert INSTEAD OF INSERT ON acks BEGIN
    INSERT OR IGNORE INTO profile_key(token) VALUES(NEW.profile);
    INSERT OR IGNORE INTO usage_record(wire,local) VALUES(unhex(NEW.id),0);
    INSERT OR IGNORE INTO usage_ack SELECT p.pk,r.pk FROM profile_key p,usage_record r
        WHERE p.token=NEW.profile AND r.wire=unhex(NEW.id);
END;
CREATE TRIGGER acks_delete INSTEAD OF DELETE ON acks BEGIN
    DELETE FROM usage_ack WHERE profile=(SELECT pk FROM profile_key WHERE token=OLD.profile)
        AND record=(SELECT pk FROM usage_record WHERE wire=unhex(OLD.id));
END;
CREATE TRIGGER remote_records_delete INSTEAD OF DELETE ON remote_records BEGIN
    DELETE FROM usage_source WHERE profile=(SELECT pk FROM profile_key WHERE token=OLD.profile)
        AND device=(SELECT pk FROM device_key WHERE token=OLD.device) AND record=(SELECT pk FROM usage_record WHERE wire=unhex(OLD.id));
END;
