CREATE TRIGGER interrupt BEFORE UPDATE ON project_info
BEGIN
    SELECT RAISE(ABORT, 'interrupted');
END;
