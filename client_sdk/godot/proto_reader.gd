extends RefCounted

## 带边界检查的Proto读取器；Godot收到的每个WebSocket包都是一个完整消息。
## Bounds-checked protobuf reader; each Godot WebSocket packet is one complete message.

var data: PackedByteArray
var offset: int = 0
var corrupted: bool = false

func _init(bytes: PackedByteArray = PackedByteArray()) -> void:
	data = bytes

func _fail(reason: String) -> void:
	offset = data.size()
	if corrupted:
		return
	corrupted = true
	push_error("ProtoReader: " + reason)

func eof() -> bool:
	return corrupted or offset >= data.size()

func tag() -> Dictionary:
	var value := varint()
	if corrupted:
		return {"field": 0, "wire": 0}
	var field := value >> 3
	if field <= 0:
		_fail("invalid protobuf field number: %d" % field)
		return {"field": 0, "wire": 0}
	return {"field": field, "wire": value & 7}

func varint() -> int:
	var value: int = 0
	var shift: int = 0
	while shift <= 63:
		if offset >= data.size():
			_fail("truncated varint")
			return 0
		var current := int(data[offset])
		offset += 1
		if shift == 63 and ((current & 0x80) != 0 or (current & 0x7e) != 0):
			_fail("varint overflow")
			return 0
		value |= (current & 0x7f) << shift
		if (current & 0x80) == 0:
			return value
		shift += 7
	_fail("varint too long")
	return 0

func sint32() -> int:
	var value := varint() & 0xffffffff
	return (value >> 1) ^ -(value & 1)

func uint32() -> int:
	return varint() & 0xffffffff

func int32() -> int:
	var value := varint() & 0xffffffff
	if value & 0x80000000:
		return value - 0x100000000
	return value

func uint64() -> int:
	return varint()

func int64() -> int:
	return varint()

func boolean() -> bool:
	return varint() != 0

func string_value() -> String:
	return bytes_value().get_string_from_utf8()

func bytes_value() -> PackedByteArray:
	var length := varint()
	if corrupted:
		return PackedByteArray()
	if length < 0 or length > data.size() - offset:
		_fail("invalid length-delimited field length: %d" % length)
		return PackedByteArray()
	var start := offset
	offset += length
	return data.slice(start, offset)

func float32() -> float:
	if 4 > data.size() - offset:
		_fail("truncated float32")
		return 0.0
	var buffer := StreamPeerBuffer.new()
	buffer.big_endian = false
	buffer.data_array = data.slice(offset, offset + 4)
	offset += 4
	return buffer.get_float()

func float64() -> float:
	if 8 > data.size() - offset:
		_fail("truncated float64")
		return 0.0
	var buffer := StreamPeerBuffer.new()
	buffer.big_endian = false
	buffer.data_array = data.slice(offset, offset + 8)
	offset += 8
	return buffer.get_double()

func skip(wire: int) -> void:
	match wire:
		0:
			varint()
		1:
			if 8 > data.size() - offset:
				_fail("truncated 64-bit field")
				return
			offset += 8
		2:
			var length := varint()
			if corrupted:
				return
			if length < 0 or length > data.size() - offset:
				_fail("invalid skipped length-delimited field length: %d" % length)
				return
			offset += length
		5:
			if 4 > data.size() - offset:
				_fail("truncated 32-bit field")
				return
			offset += 4
		_:
			_fail("unsupported protobuf wire type: %d" % wire)
