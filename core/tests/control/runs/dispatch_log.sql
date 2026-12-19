CREATE TABLE dispatch_log (id TEXT);

CREATE TRIGGER track_dispatch AFTER UPDATE OF state ON control_requests
WHEN NEW.state = 'dispatched'
BEGIN
    INSERT INTO dispatch_log VALUES (NEW.id);
END;
