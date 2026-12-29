package simee

import "encoding/json"

// Nullable is a field of a result that says one thing when it is null and another when it is absent; the comment
// on the field says which. Most fields that may be both are plain pointers, because there both mean no value.
type Nullable[T any] struct {
	// Present is whether the server sent the field, null included.
	Present bool
	// Value is nil when the field was null or absent.
	Value *T
}

// UnmarshalJSON reads the field; encoding/json calls it for null too, and not for an absent field.
func (n *Nullable[T]) UnmarshalJSON(text []byte) error {
	n.Present, n.Value = true, nil
	return json.Unmarshal(text, &n.Value)
}

// MarshalJSON writes null for a field without a value; with `omitzero` an absent one isn't written.
func (n Nullable[T]) MarshalJSON() ([]byte, error) { return json.Marshal(n.Value) }

// IsZero is whether the field was absent (what `omitzero` asks).
func (n Nullable[T]) IsZero() bool { return !n.Present }
