// Throwaway file for viewing a pull request's Codacy issues in the Codacy
// panel in Lathe. Every problem below is deliberate. Do not merge.

const unusedSetting = "debug";

function compare(value) {
  if (value == null) {
    return eval("value + 1");
  }
  var shadow = 2;
  return value;
}

function unusedHelper(unusedArgument) {
  return compare(1);
}
