-- @stream and @name are replaced only by the two built-in stream definitions.
CREATE VIEW local_@name(body,at,sample_id) AS
    SELECT body,at,lower(hex(logical)) FROM sample WHERE stream=@stream AND local=1;
CREATE VIEW remote_@name(profile,device,body,at,sample_id) AS
    SELECT p.token,d.token,v.body,v.at,lower(hex(v.logical)) FROM sample_source s
    JOIN profile_key p ON p.pk=s.profile JOIN device_key d ON d.pk=s.device
    JOIN sample v ON v.pk=s.sample WHERE v.stream=@stream;
CREATE VIEW @name_acks(profile,body) AS
    SELECT p.token,v.body FROM sample_ack a JOIN profile_key p ON p.pk=a.profile
    JOIN sample v ON v.pk=a.sample WHERE v.stream=@stream;

CREATE TRIGGER local_@name_insert INSTEAD OF INSERT ON local_@name BEGIN
    INSERT INTO sample(stream,digest,logical,at,body,local)
        VALUES(@stream,maa_digest(NEW.body),unhex(NEW.sample_id),NEW.at,NEW.body,1)
        ON CONFLICT(stream,digest) DO UPDATE SET local=1 WHERE local=0;
END;
CREATE TRIGGER remote_@name_insert INSTEAD OF INSERT ON remote_@name BEGIN
    INSERT OR IGNORE INTO profile_key(token) VALUES(NEW.profile);
    INSERT OR IGNORE INTO device_key(token) VALUES(NEW.device);
    INSERT OR IGNORE INTO sample(stream,digest,logical,at,body,local)
        VALUES(@stream,maa_digest(NEW.body),unhex(NEW.sample_id),NEW.at,NEW.body,0);
    INSERT OR IGNORE INTO sample_source SELECT p.pk,d.pk,v.pk FROM profile_key p,device_key d,sample v
        WHERE p.token=NEW.profile AND d.token=NEW.device AND v.stream=@stream AND v.digest=maa_digest(NEW.body);
END;
CREATE TRIGGER @name_acks_insert INSTEAD OF INSERT ON @name_acks BEGIN
    INSERT OR IGNORE INTO profile_key(token) VALUES(NEW.profile);
    INSERT OR IGNORE INTO sample(stream,digest,logical,at,body,local)
        VALUES(@stream,maa_digest(NEW.body),unhex(json_extract(NEW.body,'$.sampleId')),
               json_extract(NEW.body,'$.timestampMs'),NEW.body,0);
    INSERT OR IGNORE INTO sample_ack SELECT p.pk,v.pk FROM profile_key p,sample v
        WHERE p.token=NEW.profile AND v.stream=@stream AND v.digest=maa_digest(NEW.body);
END;
CREATE TRIGGER @name_acks_delete INSTEAD OF DELETE ON @name_acks BEGIN
    DELETE FROM sample_ack WHERE profile=(SELECT pk FROM profile_key WHERE token=OLD.profile)
        AND sample=(SELECT pk FROM sample WHERE stream=@stream AND digest=maa_digest(OLD.body));
END;
CREATE TRIGGER remote_@name_delete INSTEAD OF DELETE ON remote_@name BEGIN
    DELETE FROM sample_source WHERE profile=(SELECT pk FROM profile_key WHERE token=OLD.profile)
        AND device=(SELECT pk FROM device_key WHERE token=OLD.device)
        AND sample=(SELECT pk FROM sample WHERE stream=@stream AND digest=maa_digest(OLD.body));
END;
