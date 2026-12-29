// Package schema has each simee method's output schema and an example reply, and checks a reply against them.
//
// It is for the tests of a program that uses simee: decode Example("farm_status") where a server would answer, and
// Check a reply you recorded or wrote. The client package doesn't import it, so a program that doesn't either
// carries none of it.
package schema

import (
	"bytes"
	_ "embed"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"slices"
	"strconv"
	"strings"
	"sync"
)

//go:embed schemas.json
var text []byte

type table struct {
	Defs    map[string]*node
	Methods map[string]struct {
		OutputSchema json.RawMessage `json:"output_schema"`
		Example      json.RawMessage
	}
	schemas map[string]*node
}

// node is one JSON Schema, of the keywords simee writes.
type node struct {
	Ref                  string `json:"$ref"`
	AnyOf                []*node
	Enum                 []*string
	Type                 kinds
	Required             []string
	Properties           map[string]*node
	AdditionalProperties *node
	Items                *node
}

// kinds is `type`: one name or a list.
type kinds []string

func (k *kinds) UnmarshalJSON(text []byte) error {
	var one string
	if json.Unmarshal(text, &one) == nil {
		*k = kinds{one}
		return nil
	}
	return json.Unmarshal(text, (*[]string)(k))
}

var load = sync.OnceValue(func() *table {
	t := &table{schemas: map[string]*node{}}
	if err := json.Unmarshal(text, t); err != nil {
		panic("simee/schema: schemas.json: " + err.Error())
	}
	for name, method := range t.Methods {
		schema := new(node)
		if err := json.Unmarshal(method.OutputSchema, schema); err != nil {
			panic("simee/schema: " + name + ": " + err.Error())
		}
		t.schemas[name] = schema
	}
	return t
})

// Mismatch is a reply that doesn't fit its method's output schema.
type Mismatch struct {
	Method string
	// Path is where in the reply: `$.devices[0].id`.
	Path string
	Why  string
}

func (m *Mismatch) Error() string { return fmt.Sprintf("`%s`: %s %s", m.Method, m.Path, m.Why) }

// Methods are the names of all methods, sorted.
func Methods() []string {
	var names []string
	for name := range load().Methods {
		names = append(names, name)
	}
	slices.Sort(names)
	return names
}

// Output is the JSON Schema of what method answers, nil for a name that is no method. A
// `{"$ref": "#/defs/<name>"}` in it is a type of the file's `defs`.
func Output(method string) json.RawMessage {
	return slices.Clone(load().Methods[method].OutputSchema)
}

// Example is a made-up reply of method that fits its schema, nil for a name that is no method. The common methods'
// are as a server answers; the others show every key a reply can have, where a real one has those that apply.
func Example(method string) json.RawMessage {
	return slices.Clone(load().Methods[method].Example)
}

// Check returns a *Mismatch unless reply, the JSON of a result, fits the output schema of method. A key the schema
// doesn't name is fine: a newer server may add one. A string outside a closed set is not, and neither is 5.0 for an
// integer, or one past an int64. A method that answers null may answer {"unparked": true} where the call
// unparked its device first.
func Check(method string, reply []byte) error {
	schema := load().schemas[method]
	if schema == nil {
		return fmt.Errorf("simee/schema: no method `%s` in the table this client was generated from", method)
	}
	numbers := json.NewDecoder(bytes.NewReader(reply))
	numbers.UseNumber()
	var value any
	if err := numbers.Decode(&value); err != nil {
		return fmt.Errorf("simee/schema: the reply is not JSON: %w", err)
	}
	if _, err := numbers.Token(); !errors.Is(err, io.EOF) {
		return errors.New("simee/schema: the reply is more than one JSON value")
	}
	if found := schema.mismatch(value, "$"); found != nil {
		found.Method = method
		return found
	}
	return nil
}

func is(kind string, value any) bool {
	switch v := value.(type) {
	case nil:
		return kind == "null"
	case bool:
		return kind == "boolean"
	case string:
		return kind == "string"
	case json.Number:
		return kind == "number" || kind == "integer" && whole(v)
	case []any:
		return kind == "array"
	default:
		return kind == "object"
	}
}

// whole says whether n is an integer the client can decode: an int64.
func whole(n json.Number) bool {
	_, err := strconv.ParseInt(n.String(), 10, 64)
	return err == nil
}

func show(value any) string {
	text, _ := json.Marshal(value)
	if runes := []rune(string(text)); len(runes) > 80 {
		return string(runes[:80])
	}
	return string(text)
}

// mismatch is where and how value doesn't fit, as the server's own check finds it.
func (n *node) mismatch(value any, at string) *Mismatch {
	if name, ok := strings.CutPrefix(n.Ref, "#/defs/"); ok {
		return load().Defs[name].mismatch(value, at)
	}
	if n.AnyOf != nil {
		var each []string
		for _, alternative := range n.AnyOf {
			found := alternative.mismatch(value, at)
			if found == nil {
				return nil
			}
			each = append(each, found.Path+" "+found.Why)
		}
		return &Mismatch{Path: at, Why: fmt.Sprintf("is none of %d shapes (%s)", len(each), strings.Join(each, "; "))}
	}
	if n.Enum != nil {
		said, isText := value.(string)
		if slices.ContainsFunc(n.Enum, func(one *string) bool {
			return one == nil && value == nil || one != nil && isText && *one == said
		}) {
			return nil
		}
		return &Mismatch{Path: at, Why: fmt.Sprintf("is %s, not one of %s", show(value), show(n.Enum))}
	}
	if len(n.Type) > 0 && !slices.ContainsFunc(n.Type, func(kind string) bool { return is(kind, value) }) {
		return &Mismatch{Path: at, Why: fmt.Sprintf("is %s, not %s", show(value), strings.Join(n.Type, " or "))}
	}
	switch v := value.(type) {
	case map[string]any:
		for _, key := range n.Required {
			if _, has := v[key]; !has {
				return &Mismatch{Path: at, Why: "has no `" + key + "`"}
			}
		}
		keys := make([]string, 0, len(v))
		for key := range v {
			keys = append(keys, key)
		}
		slices.Sort(keys)
		for _, key := range keys {
			of := n.Properties[key]
			if of == nil {
				of = n.AdditionalProperties
			}
			if of == nil {
				continue
			}
			if found := of.mismatch(v[key], at+"."+key); found != nil {
				return found
			}
		}
	case []any:
		for i, item := range v {
			if n.Items == nil {
				break
			}
			if found := n.Items.mismatch(item, fmt.Sprintf("%s[%d]", at, i)); found != nil {
				return found
			}
		}
	}
	return nil
}
