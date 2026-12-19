CREATE TRIGGER interrupt_submission AFTER INSERT ON control_owners
BEGIN
    SELECT RAISE(ABORT, 'interrupted during acceptance');
END;
