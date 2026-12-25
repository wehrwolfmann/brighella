program t08twice;
{ the smallest twin: a function, a boolean and a built-in }
{ expect: version 3.x; function twice result-slot 1; builtin random }
{ expect: method twice booleans 0; method R booleans 1 }
var n: integer;
function twice(a: integer): integer; begin twice := a * 2; end;
begin
  n := twice(random(10));
  if n > 4 then n := 0;
end.
