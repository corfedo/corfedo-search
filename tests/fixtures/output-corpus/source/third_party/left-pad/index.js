module.exports = function leftPad(text, length, fill) {
  return String(text).padStart(length, fill);
};
